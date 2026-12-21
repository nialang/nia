# Language Reference

This document defines the syntax and meaning of Nia source code. It is a
reference, not a tutorial; the chapters of [Learning Nia](../learn/README.md)
introduce the same material in order. Data representation and the C boundary
are specified in the [ABI reference](abi.md), and the operations in
`std::builtin` are listed in the [builtins reference](builtins.md).

Nia is statically typed and has no garbage collector, exceptions, implicit
allocation, ownership checker, or destructors. Allocation and resource
management are ordinary library operations.

Contents:

1. [Overview](#overview)
2. [Programs](#programs)
3. [Lexical Structure](#lexical-structure)
4. [Types](#types)
5. [Declarations](#declarations)
6. [Patterns](#patterns)
7. [Statements And Expressions](#statements-and-expressions)
8. [Closures](#closures)
9. [Constant Evaluation](#constant-evaluation)
10. [Generics](#generics)
11. [Methods](#methods)
12. [Traits](#traits)
13. [Modules And Visibility](#modules-and-visibility)
14. [Unchecked Operations And Traps](#unchecked-operations-and-traps)

## Overview

A complete program that uses most of the core forms:

```nia
using std::process;

struct Pair[T, U] {
    first: T,
    second: U,
}

struct Vec2 {
    x: i32,
    y: i32,
}

extend Vec2 {
    fun len2(&self) i32 {
        self.x * self.x + self.y * self.y
    }
}

fun add(a: i32, b: i32) i32 {
    a + b
}

fun sum(xs: &[i32]) i32 {
    let mut total = 0;
    for &value in xs {
        total += value;
    }
    total
}

fun score(answer: Pair[i32, i32]) i32 {
    match answer.first {
        0..10 => answer.second,
        10..=42 => answer.first + answer.second,
        _ => 0,
    }
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;

    let v = Vec2 { x: 3, y: 4 };
    let values = [add(40, 2), v.len2(), 7];
    let pair = Pair[i32, i32] { first: values[0], second: sum(values) };

    if score(pair) != 116 {
        return process::ExitCode(1)!;
    }

    !()
}
```

## Programs

Nia source files use the `.nia` extension and contain UTF-8 text. Each file is
one [module](#modules-and-visibility).

Program startup is supplied by the selected runtime; see the
[runtime model](platform-support.md#runtime-model). With the `freestanding`
runtime the program's root module declares a public `main` with this signature:

```nia
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    !()
}
```

Returning `!()` reports success. Returning an error such as
`process::ExitCode(1)!` terminates the process with that status. Under the
`bare` runtime no entry contract applies, and a function named `main` is an
ordinary function.

A package's `build.nia` is an ordinary Nia program that uses `std::build`; see
[Custom Builds](../guides/build-scripts.md).

## Lexical Structure

The compiler accepts up to 64 nested delimiters, counting parentheses,
brackets, and braces together. Delimiter characters inside literals and
comments do not count.

### Comments And Whitespace

A line comment starts with `//` and runs to the end of the line. There are no
block comments. Whitespace separates tokens and is otherwise insignificant,
with one exception: in a type, generic arguments must follow the type name
directly, so `Pair[i32]` is a type while `Pair [i32]` is not.

Consecutive full-line comments beginning with `///` document the declaration
immediately below them. Place them before any attributes or visibility marker.
A blank line or another kind of comment ends the group. Use a line containing
only `///` for a paragraph break within the documentation. The language server
shows these comments with the declaration in hovers and completions and with
function signatures at calls.

### Identifiers

An identifier starts with an ASCII letter or `_` and continues with ASCII
letters, digits, or `_`. A lone `_` is not an identifier; it is the wildcard
and inference token. Identifiers are ASCII-only; character and string literal
contents are not restricted.

### Keywords

These words are reserved and cannot be used as identifiers:

```text
and       as        bool      break     const     continue  defer
else      enum      extend    extern    false     for       fun
if        in        is        let       loop      match     module
mut       never     not       null      opaque    or        pub
return    root      self      Self      static    struct    super
trait     true      type      union     using     where     while
```

The other primitive type names (`i32`, `u8`, `usize`, `f64`, `char`, and so on)
are not keywords; they are predeclared type names. `Fun` followed by `(` is the
[callable view](#callable-views) type constructor. `()` is the unit type and has
no keyword spelling.

### Integer Literals

```nia ignore
0
42
0xff
0b1010
0o755
1_000_000
```

Prefixes are `0x` (hexadecimal), `0b` (binary), and `0o` (octal); the letter
may also be upper case. Without a prefix the literal is decimal, and leading
zeros do not make it octal. An `_` may appear only between two digits valid
for the radix. A literal may end with a type suffix:

```text
i8 i16 i32 i64 i128 isize
u8 u16 u32 u64 u128 usize
```

```nia fragment
let mask = 0xffu8;
let bits = 0b1010_0000u8;
let mode = 0o755usize;
```

A suffix fixes the literal's type; the value must fit in it. An unsuffixed
integer literal takes its type from context and defaults to `i32` when no
context applies.

### Floating-Point Literals

```nia ignore
1.0
1e3
1_000.5
1.0e-3
```

A floating-point literal is decimal. It has a fractional part (`.` followed by
at least one digit), an exponent (`e` or `E`, an optional sign, and digits), or
both, and may end with `f32` or `f64`. `1.5f32` and `1.0e-3f64` are valid;
`1.` and `.5` are not literals, and `1f32` is an error, because `1` is an
integer literal and `f32` is not an integer suffix. The value must be finite in
its type. An unsuffixed floating-point literal takes its type from context and
defaults to `f64`.

### Numeric Literal Typing

For a built-in binary arithmetic, bitwise, comparison, or equality operator
whose operands share a numeric type, a typed operand supplies the type of an
unsuffixed literal on either side, and of arithmetic over unsuffixed literals:
with `n: u8`, `n + (1 + 2)` is `u8` arithmetic. An `if` or `match` whose every
result is such a literal or arithmetic takes the type the same way, so
`n - (if c { 1 } else { 0 })` is `u8` arithmetic too. A suffix is never
overridden by the other operand. The count of a shift is typed independently
and does not influence the type of the shifted value. How the branches of an
`if` or `match` agree on one type is specified under [If](#if).

A tuple or array literal with such an element is typed the same way, element
by element: with `pair: (u8, bool)`, `pair == (1, true)` makes `1` a `u8`. An
element that has no type of its own, such as `null`, an omitted member, or
`[]`, makes the whole literal take its type from context.

An expected optional or error-union type passes its payload type to the
constructed value: in a function returning `?usize`, `return ?0;` makes `0` a
`usize`. Wrapping does not force the literal to default to `i32`. A present
optional of such a literal, such as `?1`, is itself typed by its context in
the same places: with `other: ?u8`, `if c { ?1 } else { other }` is `?u8`.

### Character And String Literals

| Form | Example | Type |
| --- | --- | --- |
| Character | `'a'`, `'\n'`, `'中'` | `char` (one Unicode scalar value) |
| Byte character | `b'a'`, `b'\0'` | `u8` (must decode to exactly one byte) |
| String | `"nia"`, `"中a"` | `[char; N]`, N = number of scalar values |
| Byte string | `b"nia\0"` | `[u8; N]`, N = number of bytes |

String literals are arrays, not pointers. `"nia"` is the same value as
`['n', 'i', 'a']`, and `b"nia\0"` is the same value as
`[b'n', b'i', b'a', b'\0']`. Non-ASCII characters inside a byte string or byte
character are encoded as UTF-8. A string literal cannot contain a raw line
break; write `\n`.

Escape sequences:

| Escape | Meaning |
| --- | --- |
| `\n` | line feed (U+000A) |
| `\r` | carriage return (U+000D) |
| `\t` | horizontal tab (U+0009) |
| `\\` | backslash |
| `\'` | single quote |
| `\"` | double quote |
| `\0` | NUL (U+0000) |
| `\xHH` | exactly two hex digits; a byte in byte literals, scalar U+00HH otherwise |
| `\u{H...}` | one to six hex digits naming a Unicode scalar value; UTF-8 bytes in byte literals |

Any other character after `\` is an error.

Adjacent string literals with the same prefix form one literal. This is
source-level concatenation, and mixing `"..."` with `b"..."` is an error:

```nia fragment
let greeting =
    "hello, "
    "world\n";
let bytes =
    b"ni"
    b"a\0";
```

A string literal is an array value. Where a slice such as `&[char]` or
`&[u8]` is expected, the literal can be written directly; Nia takes its address
and views the array as a slice. Writing the `&` explicitly is equivalent:

```nia fragment
let text: &[char] = "nia";
let bytes: &[u8] = b"nia";
let explicit: &[char] = &"nia";
```

The literal is a temporary of the enclosing block, so such a slice must not
outlive that block; data that must, or that foreign code keeps, goes in a
[`static`](#statics). There is no conversion from an array or slice to a
pointer to its first element. A C string is written with its terminating `\0`
and passed as that pointer, which the built-in method
[`ptr()`](builtins.md#built-in-methods) returns; `&bytes[0]` is equivalent for
a non-empty array:

```nia
extern fun puts(text: &u8) i32;

fun greet() {
    _ = puts(b"hello\0".ptr());
}
```

The [C interop guide](../guides/c-interop.md#c-strings) shows the patterns.

### Boolean And Null Literals

`true` and `false` have type `bool`. `null` is the empty
[optional](#optional-and-error-union-types) value and needs an expected
optional type.

## Types

### Primitive Types

| Type | Values |
| --- | --- |
| `i8` `i16` `i32` `i64` `i128` `isize` | signed integers; `isize` has the target pointer width |
| `u8` `u16` `u32` `u64` `u128` `usize` | unsigned integers; `usize` has the target pointer width |
| `f32` `f64` | IEEE-754 binary32 and binary64 |
| `bool` | `true`, `false` |
| `char` | a Unicode scalar value |
| `()` | the unit value `()` |
| `never` | no values |

Every integer type has associated constants `MIN` and `MAX`, such as
`i32::MAX`.

`()` is also the zero-element tuple. A function without a written return type
returns `()`.

`never` is the type of expressions that do not complete normally: calls to
functions returning `never`, and blocks or `match` arms that end in `return`,
`break`, `continue`, or a `loop` with no reachable exit. (`return`, `break`,
`continue`, and `loop` themselves are statements.) A `never` expression is
accepted wherever a value is expected. `never` is valid as a function or
function-pointer return type; it is not valid as the type of a variable, field,
parameter, or array element.

### SIMD Vector Types

A vector type name is a lane type, `x`, and a decimal lane count of at least 1:
`u8x16`, `i32x4`, `f32x8`, `boolx16`. Lane types are the integer types, `f32`,
`f64`, and `bool`. Vector names are predeclared like the scalar names.

- Integer and floating-point vectors support the arithmetic operators lane by
  lane. Integer vectors also support the bitwise operators and shifts; a shift
  count is a vector of the same type (splat a scalar for a uniform count).
- Comparisons produce a mask vector `boolxN` with the same lane count.
- `boolxN` mask vectors support the bitwise operators but not arithmetic,
  negation, or shifts.

Integer-vector arithmetic follows the scalar
[trap rules](#unchecked-operations-and-traps) for every lane: if any lane traps,
the whole operation traps. Vectors are created and inspected with `splat`,
`extract`, `insert`, and `bitmask` from [`std::builtin`](builtins.md#simd).
Layout is in the [ABI reference](abi.md#simd-vectors).

```nia
using std::builtin;

fun lanes() u8 {
    let a: u8x4 = builtin::splat[u8x4](3);
    let b = builtin::insert(a, 1, 7);
    let sum = a + b;
    let mask: boolx4 = sum == builtin::splat[u8x4](6);
    builtin::bitmask(mask)
}
```

### Tuples

Tuple types are written `(T0, T1, ...)`. A one-element tuple needs a trailing
comma, `(T,)`; without it the parentheses only group. Tuple values and tuple
patterns use the same syntax. `.0`, `.1`, `.10` select an element by position;
the position is a decimal literal without leading zeros, and an out-of-range
position is an error. An element selection is a place when its base is a place.

```nia fragment
let pair = (1, true);
let (number, flag) = pair;
let single = (5,);
let first = pair.0 + single.0;
```

`std` implements `Eq` for tuples of up to eight elements, including `()`,
when every element type implements it: two tuples are equal when their
elements are equal in order. A tuple literal takes its element types from the
other operand, as an unsuffixed literal does, so `pair == (1, true)` compares
with `pair: (u8, bool)`.

### Pointers

| Type | Meaning |
| --- | --- |
| `&T` | read-only pointer |
| `&mut T` | writable pointer |
| `^T` | read-only volatile pointer |
| `^mut T` | writable volatile pointer |

Pointers are plain values; Nia has no borrow checker and does not track
lifetimes. It rejects only the direct cases in which an address of a call's own
storage outlives the call; see
[Addresses Of A Call's Storage](#addresses-of-a-calls-storage). Read-only and
writable pointers are distinct types. `&mut T` is accepted where `&T` is
expected, and `^mut T` where `^T` is. Other changes of pointer type are
explicit [casts](#casts), except the conversions to [slices](#slices),
[trait objects](#trait-object-coercion-and-dispatch), and
[callable views](#callable-views) described with those types. There is no
pointer arithmetic: cast to `usize`, compute, and cast back.

`&place` takes a read-only pointer and `&mut place` a writable one; `&mut`
requires a writable place. `p.*` dereferences. Reads and writes through `^T`
and `^mut T` are volatile accesses; `^T` cannot be written through.

```nia
fun readReg(reg: ^u32) u32 {
    reg.*
}

fun writeReg(reg: ^mut u32, value: u32) {
    reg.* = value;
}
```

Taking the address of a value that is not a place, such as `&42i32` or
`&makePoint()`, creates a temporary that lives until the end of the enclosing
block and yields a pointer to it. A `never` expression cannot be addressed.

When a value of type `T` is used where `&T` is expected, Nia takes its address
implicitly, so `&` may be left out of arguments, initializers, returns, and
method receivers. Any place or temporary value except a `never` expression can
receive a read-only address this way, and a temporary lives until the end of
the enclosing block, as with an explicit `&`. Returning a string literal as
`&[char]` therefore returns the address of a temporary, which is rejected.
Where `&mut T` is expected, the address is taken implicitly only from a
writable place, never from a temporary or a read-only value. At most one `&` is
added: a `T` never becomes a `&&T`. No address is taken implicitly for a
volatile pointer `^T` or `^mut T`. Idiomatic code relies on the implicit
address and writes `&` or `&mut` only where a pointer is wanted as a value of
its own, or where no implicit address applies, such as a slice `&xs[a..b]`.

Combined with the array-to-slice conversion described under [Slices](#slices),
the implicit address lets an array value or a string literal be passed where a
slice is expected. The array itself is still not a slice. Function items and
closures are converted where a function pointer or callable view is expected;
see
[Function Items And Function Pointers](#function-items-and-function-pointers)
and [Closures](#conversion-to-views-and-function-pointers).

`opaque` is an incomplete type usable only as a pointer target: `&opaque`,
`&mut opaque`, `^opaque`, `^mut opaque`. It has no values, fields, or
dereference.

#### Addresses Of A Call's Storage

A call's locals, by-value parameters, and temporaries end when it returns, and
a temporary ends sooner, at the end of its block. An address of that storage
must not outlive the call. The compiler rejects one that reaches:

- the call's result or returned error, directly or inside an aggregate,
  optional, or error union;
- a `static`;
- memory reached through a parameter, such as `out.* = &value` or
  `out[0] = &value` where `out` points to the caller's storage.

The address is followed through bindings, assignments, aggregates, pointer
conversions, ranges over arrays, and branches, including a branch that returns
early. Calls are not followed: their results are not assumed to point into the
caller's storage, so `return find(&key)` is accepted. A value read through a
pointer is not the pointer itself, so returning `holder.*.field` is accepted
even when `holder` points to a local. Captured bindings live in closure state,
which the caller holds, so a closure may return their addresses; its own
locals and parameters follow the rule above. Addresses of zero-sized storage,
such as `&[]` used as an empty slice, are exempt: nothing can be read through
them.

Storage that outlives the call is the caller's, reached through a parameter,
or a `static`:

```nia
static greeting: [char; 5] = "hello";

fun message() &[char] {
    greeting
}

fun first(items: &[u8]) &u8 {
    &items[0]
}
```

Other ways of outliving the storage, such as passing an address to a function
that keeps it, are not detected; see
[Unchecked Operations And Traps](#unchecked-operations-and-traps).

### Arrays

`[T; N]` is an array of `N` elements; the length is a compile-time `usize`
and part of the type. Array literals list elements or repeat one value:

```nia fragment
let xs = [1, 2, 3];                        // [i32; 3]
let wide = [1i64, 2, 3];                   // [i64; 3]
let inferred: [i32; _] = [4, 5, 6];        // `_` takes the literal's length
let zeros: [[i32; 3]; 2] = [[0; 3]; 2];    // [value; count]
let empty: [i32; 0] = [];
```

All elements share one type. A suffix or typed element fixes it, and an
expected array type applies to every element; conflicting element types are an
error (`[1u8, 2u64]` does not widen). An empty literal needs an expected type.
The repeat count must be a compile-time `usize`. `[T; _]` is valid only where
an array or string literal supplies the length.

`std` implements `[T; N] : Eq[[T; N]]` when `T: Eq[T]`: two arrays are equal
when their elements are equal in order. As with tuples, an array literal takes
its element type from the other operand, so `bytes == [1, 2, 3]` compares with
`bytes: [u8; 3]`, and `[]` compares with an empty array. Slices are compared
with `equals` from `std::slice`.

An array value is not a slice or a pointer. Where a pointer or slice is
expected, its address is taken implicitly as described under
[Pointers](#pointers). `arr[i]` indexes an array; it is a place when `arr` is
a place.

#### Lengths In Generic Code

In a generic body, a length or repeat count may also be a const parameter,
`std::builtin::size` or `align` of a generic type, or a computation over
these. Its value comes from each instance, but the body is checked once for
all of them, so such lengths are compared symbolically:

- A const parameter matches itself, and a layout query matches the same query
  of the same type.
- A computation such as `N + 1` keeps its operand types, operation order, and
  resolved callees, and matches only the same computation. A local `const` or
  an alias stands for its initializer's computation.
- A closed operand is its value, so `N + (1 + 2)` and `N + 3` are the same
  computation.
- A number never matches an open computation, even where some instance would
  make the two equal. The compiler does not reorder, cancel, or invert
  arithmetic to prove equality or to infer a parameter: `N + 1` and `1 + N`
  are different lengths.

```nia
fun filled[N: usize](value: u8) [u8; N] {
    [value; N]                  // `[value; 4]` is an error, even for `filled[4]`
}

fun scratchLen[T]() usize
where T: Sized {
    let bytes = [0u8; std::builtin::size[T]()];
    bytes.len()
}

fun value[N: usize]() usize { N }

fun forward[N: usize]() usize {
    const M: usize = N;
    const K = M;
    value[K]()
}
```

Symbolic computations can supply array lengths, repeat counts, explicit const
arguments, and local `const` initializers. A local `const` that holds one can
itself be passed as a const argument, as `K` is above; its value is resolved
separately for each instance. A computation consists of operators, casts,
`if`, `match` on a scalar value with literal, path, and range patterns, array
literals and indexing, and `const fun` calls. Other code, including loops and
local state, goes into a `const fun`, whose body runs during
[constant evaluation](#constant-evaluation) once its arguments are concrete.
Each operand has the type its context gives it, and a literal that does not fit
that type is an error rather than wrapping. A type alias whose target computes
a length binds the computation to the alias's arguments: with
`type Bytes[Q: usize] = [u8; Q + 1];`, `Bytes[3]` is `[u8; 4]`.

```nia
const fun foldedNext[N: usize]() usize { N + 1 }
const four: usize = foldedNext[3]();

fun scratch[N: usize]() usize {
    const M = foldedNext[N]();
    let bytes = [0u8; N + 1];
    value[M]() + bytes.len()
}

fun value[N: usize]() usize { N }
```

The generic body is type checked once. Each concrete instance that is used then
evaluates the constants it requires, including unused local constants, without
type checking the body again; an error in that evaluation, such as an overflow,
is reported for the instance. `and`, `or`, `if`, and `match` evaluate only the
selected operands, so `std::builtin::error` or `trap` in a branch that is not
selected is never reached. Arithmetic in code that runs follows the runtime
[trap rules](#unchecked-operations-and-traps).

### Slices

`&[T]` and `&mut [T]` are pointers to a run of elements together with its
length. `[T]` itself is unsized and appears only behind a pointer or as an
`extend` target. A slice is formed by range-indexing a base and taking the
address:

```nia fragment
let mut xs: [i32; 4] = [1, 2, 3, 4];
let all = &xs[..];          // &[i32], length 4
let middle = &xs[1..3];     // &[i32], length 2
let tail = &mut xs[2..];    // &mut [i32], length 2
tail[0] = 10;
```

The base may be an array, a slice, or a pointer. A pointer `&T` is treated as
pointing at the first of a run of `T` values: an omitted upper bound is 1, so
`&p[..]` has length 1, and an explicit range is taken as given (`&p[0..12]`
claims twelve elements; the program is responsible for that claim). For a
pointer to an array, the elements of that run are whole arrays, so `p[1]` is
the array after `p.*`; write `p.*[1]` to index inside the array. An index may
have any integer type. Range bounds in slicing have type `usize`, and
unsuffixed literals in them are inferred as `usize`.

A writable slice requires writable elements: slicing an array value with
`&mut` needs a writable array place, and slicing through a pointer or slice
follows the pointee, not the binding that holds it. `&mut` on a `&[T]` base is
an error. A bare range index such as `xs[..]` is not a value; write `&xs[..]` or
`&mut xs[..]`.

Indexing a slice yields a place: read-only for `&[T]`, writable for `&mut [T]`,
even when the slice itself comes from a call.

When the expected type is exactly `&[T]` or `&mut [T]`, a pointer to an array
converts to a slice of the whole array: `&[T; N]` to `&[T]`, and `&mut [T; N]`
to `&mut [T]` or `&[T]`. An array value reaches a slice through the implicit
address described under [Pointers](#pointers) followed by this conversion.

Method calls apply the same steps to the receiver when the array type has no
matching method of its own but the slice type does, so `bytes.ptr()` and the
slice methods of `std::slice` work on arrays directly. A method that takes
`&mut self` on a slice needs a writable array place: a `let mut` array or an
array behind a writable pointer, never a `let` binding, a temporary, or a
read-only array pointer. `len()` is implemented for arrays, array pointers,
and slices alike; see [Built-In Methods](builtins.md#built-in-methods).

```nia
fun first(xs: &[i32]) i32 {
    xs[0]
}

fun clear(xs: &mut [i32]) {
    xs[0] = 0;
}

fun useArrays() i32 {
    let mut arr = [1, 2, 3];
    clear(arr);
    let count = arr.len() as i32;
    first(arr) + first([4, 5, 6]) + count
}
```

Indexing and slicing an array or slice check bounds and trap when they fail;
through a pointer they do not. See
[Unchecked Operations And Traps](#unchecked-operations-and-traps). The standard
library's `get` returns an optional instead of trapping.

### Ranges

Range expressions and range types share six shapes:

| Expression | Type | `start()` | `end()` |
| --- | --- | --- | --- |
| `a..b` | `T..T` | yes | yes |
| `a..=b` | `T..=T` | yes | yes |
| `a..` | `T..` | yes | no |
| `..b` | `..T` | no | yes |
| `..=b` | `..=T` | no | yes |
| `..` | `..` | no | no |

Range types are structural: no declaration names them. Both bounds of a
bounded range have the same integer type. Ranges are ordinary values, and the
[built-in methods](builtins.md#built-in-methods) `start()` and `end()` return
their bounds. An omitted slice bound is supplied by the slicing operation, not
by rewriting the range. `a..b`, `a..=b`, and `a..` are iterable in
[`for` loops](#loops).

```nia
fun span() usize {
    let r = 2usize..5;
    r.end() - r.start()
}
```

### Optional And Error Union Types

`?T` is an optional `T`. `?value` constructs the present case and `null` the
empty case. Both need the full optional type from context; an expected `?T`
is also the expected type of `value`.

`E!T` is an error union with error type `E` and success type `T`. `!value`
constructs the success case and `value!` the error case. Both constructors
require an expected `E!T`; `let x = !10i32;` is an error because `E` is unknown.

```nia fragment
let present: ?i32 = ?10;
let absent: ?i32 = null;
let ok: u8!i32 = !10;
let failed: u8!i32 = 2!;
```

In types, `?` binds tighter than `!`, and `!` groups to the right:
`?E!T` is `(?E)!T`, and `A!B!C` is `A!(B!C)`. Use parentheses for other
groupings, such as `?(E!T)`.

Values are inspected with [patterns](#patterns) and propagated with
[`.?`](#propagation).

`std` implements `?T : Eq[?T]` when `T: Eq[T]`: two optionals are equal when
both are `null`, or both are present with equal values. A `null` or `?value`
operand takes the other operand's type, as an omitted enum member does, so
`found == null` and `found == ?2` compare with `found: ?usize`. The pattern
condition `found is null` and the method `isNull()` of `std::option` test the
case without requiring `T: Eq[T]`.

### Structs, Unions, And Enums

Struct, union, and enum types are nominal and introduced by
[declarations](#declarations). Type aliases do not create new types.

### Function Items And Function Pointers

The name of a declared function is a function item: a zero-sized value that
names one definition, or one instance of a generic definition. Calling it is a
direct call. A function item can be stored in a local:

```nia
fun add(a: i32, b: i32) i32 {
    a + b
}

fun id[T](x: T) T {
    x
}

fun callItems() i32 {
    let f = add;
    let g = id[i32];
    f(1, 2) + g(3)
}
```

`&fun(A, B) R` is a thin function pointer; an omitted `R` means `()`. Only the
read-only form exists: `&mut fun` is an error. A function item is converted to
a thin pointer where that pointer type is expected, as an argument,
initializer, field, element, or return value. Without an expected pointer
type, `&name` requests the conversion and a bare `name` stays a function item.
A generic function must be instantiated first (`id[i32]`, not `id`). Where a
[callable view](#callable-views) is expected, the function item first becomes
a thin pointer and then a view, so `name` may be passed directly.

`&extern fun(A, B) R` is a pointer to a function with the C calling
convention, formed the same way from an `extern fun`; `extern` appears only in
the type. Function pointers describe runtime calls and cannot be called during
[constant evaluation](#constant-evaluation).

```nia continued
fun pointers() i32 {
    let p = &add;                       // no expected type: &fun(i32, i32) i32
    let q: &fun(i32) i32 = id[i32];     // converted by the expected type
    p(1, 2) + q(3)
}
```

A non-unit enum variant converts to a function pointer the same way; see
[Enums](#enums). An inherent associated function or unbound method such as
`Vec2::len2` is also a function item, with the same conversions to pointers and
callable views; `&Vec2::len2` requests a pointer explicitly. The receiver
remains the first parameter, and no instance is captured; see
[Methods](#methods).

### Callable Views

`Fun(A, B) R` is the unsized interface shared by all callables with parameter
types `A, B` and return type `R`: [closures](#closures), functions, methods,
and enum constructors. An omitted `R` means `()`. It is used only behind a
pointer:

| Type | Meaning |
| --- | --- |
| `&Fun(A) R` | read-only callable view |
| `&mut Fun(A) R` | writable callable view |

A view is a non-owning value that refers to a closure's state or to a function;
it never allocates, frees, or extends the life of that state. `Fun` types
cannot be variadic. A view is created by passing a closure, a function item, or
a function pointer where a callable view is expected, or by taking the address
of a closure there; see [Closures](#closures) for the rules. `&Fun(...)` and
`&fun(...)` are different types. The representation is in the
[ABI reference](abi.md#callable-views-and-closures).

### Trait Objects

When the pointee of `&` or `&mut` is a trait, the pointer is a trait object:
`&Trait`, `&mut Trait`, or with arguments and associated-type bindings
`&Source[Item = i32]`. A bare trait name is not a value type. Trait objects
dispatch dynamically; see [Trait Objects](#trait-object-coercion-and-dispatch).

## Declarations

A source file is a sequence of items. Every item may be preceded by
[attributes](#attributes), and every item except an `extend` block by a
[visibility](#visibility) modifier:

| Item | Form |
| --- | --- |
| Function | `fun name(params) Return { body }`, `const fun ...` |
| External function | `extern fun name(params) Return;` or with a body |
| Struct | `struct Name { field: T, ... }`, `struct Name(T, ...)`, `extern struct` |
| Union | `union Name { field: T, ... }`, `extern union` |
| Enum | `enum Name { Variant, ... }`, `enum Name: Backing { ... }` |
| Type alias | `type Name = T;` |
| Trait | `trait Name { ... }` ([Traits](#traits)) |
| Extension | `extend Type { ... }`, `extend Type : Trait { ... }` ([Methods](#methods)) |
| Static | `static name: T = value;`, `static mut`, `extern static` |
| Constant | `const name: T = value;` |
| Module | `module name;` ([Modules](#modules-and-visibility)) |
| Import | `using path;` ([Modules](#modules-and-visibility)) |

Top-level `let` is not allowed; global storage uses `static`.

### Functions

```nia
fun square(x: i32) i32 {
    x * x
}

fun abs(x: i32) i32 {
    if x < 0 {
        return -x;
    }
    x
}
```

Parameters are `name: Type`. A parameter written `_: Type` takes its argument
but binds no name, as an implementation of a trait method does when it needs
only some of the arguments. The return type follows the parameter list; when
omitted it is `()`. The body is a [block](#blocks), and its tail expression is
the return value. `return expr;` returns early, and `return;` returns `()`.
`const fun` declares a function that can also run during
[constant evaluation](#constant-evaluation). Generic parameters and `where`
clauses are described in [Generics](#generics).

### External Functions And Statics

`extern` declares or defines a symbol with the C ABI of the target. Visibility
comes first: `pub extern fun`, never `extern pub fun`.

```nia
extern fun puts(text: &u8) i32;              // declared, defined elsewhere
extern fun printf(format: &u8, ...) i32;     // variadic declaration
extern fun notify(code: i32);                // returns ()

pub extern fun nia_add(a: i32, b: i32) i32 { // defined here, callable from C
    a + b
}

extern static errno: i32;                    // declared, defined elsewhere
extern static mut shared_counter: usize;
extern static mut nia_ticks: u64 = 0;        // defined here, visible to C
```

- A bodyless `extern fun` declares a foreign function; with a body it defines a
  C-callable function. Both use the source name as the symbol name. A
  definition is part of the program even when no Nia code calls it.
- `extern static` without an initializer declares foreign storage; with one it
  defines C-visible storage, initialized like any static. Both require a type
  and use the source name as the symbol name. A definition is part of the
  program even when no Nia code reads it. A static without `mut` is read-only
  storage, for C code as well.
- `@[linkName("symbol")]` renames the symbol a declaration (a bodyless
  `extern fun` or an `extern static` without an initializer) refers to.
  `@[exportName("symbol")]` renames the symbol a definition exports. Neither
  applies to other items; there is no attribute that gives an ordinary
  function a C symbol name.
- `@[section("name")]` places an `extern fun` or `extern static` definition in
  the named section of the object file, for a linker script to collect.
- `...` makes a declaration variadic. Only bodyless `extern fun` declarations
  can be variadic.
- `extern fun` cannot be `const` or generic.

There are no `extern { ... }` blocks and no ABI strings. Which types may cross
the boundary, symbol names, argument promotion for variadic calls, and which
modules' `extern` definitions a program contains are specified in the
[ABI reference](abi.md#the-c-abi-boundary); the
[C interop guide](../guides/c-interop.md) shows the patterns.

### Structs

```nia
struct Point {
    x: i32,
    y: i32,
}

struct Meters(f64)
```

A struct has named fields, or positional fields in the tuple form
`struct Name(T, ...)` (at least one). Fields have no visibility modifier.
Ordinary struct layout is chosen by Nia and may differ from declaration order;
`extern struct` uses C layout in declaration order (see
[ABI](abi.md#structs)). Tuple structs cannot be `extern`.

Construction names the type. A field initializer `x` is shorthand for `x: x`.
Inside an `extend` block `Self { ... }` names the extended type. When an
expected type is known, the name may be omitted with `.{ ... }`:

```nia continued
fun points() i32 {
    let x = 1;
    let p = Point { x, y: 2 };
    let q: Point = .{ x: 3, y: 4 };
    let m = Meters(2.5);
    p.x + q.y + m.0 as i32
}
```

A bare `{ x: 1 }` is a block, not a struct literal. Fields are accessed with
`value.field` (and tuple-struct fields with `.0`, `.1`); access through a
pointer dereferences automatically.

### Unions

```nia
union Bits {
    i: i32,
    f: f32,
}
```

A union literal initializes exactly one field: `Bits { i: 42 }`. Unions are
untagged: writing a field overwrites the shared storage, and reading a
different field reinterprets the same bytes. Such a read is meaningful only
when the program knows the representation is valid. Unions may be generic.
`extern union` uses C layout. Size and field offsets are in the
[ABI reference](abi.md#unions).

### Enums

```nia
enum Color: u8 {
    Black,
    White,
    Red = 10,
}

enum Event {
    Quit,
    Data(i32),
    Resize { width: i32, height: i32 },
}
```

An enum lists variants. A variant is unit-like, carries a tuple payload
(`Data(i32)`), or carries named fields (`Resize { ... }`). Any variant may have
an explicit integer value (`Red = 10`); otherwise values start at 0 and
increase by one from the previous variant. The backing integer type follows `:`
and defaults to `u8`; every value must fit in it.

Enums take [generic](#generics) parameters as structs and unions do. The
parameters are substituted in every variant payload, and each instance has its
own representation:

```nia
enum Packet[T, N: usize] {
    Value(T),
    Bytes([u8; N]),
    Empty,
}

fun example() Packet[i32, 4] {
    .Value(7)
}
```

Variants are named through the enum: `Color::Black`, `Event::Data(1)`,
`Event::Resize { width: 1, height: 2 }`. Where the expected type is an enum,
the owner may be omitted: `.Black`, `.Data(1)`,
`.Resize { width: 1, height: 2 }`.

An enum value casts to any integer type. Integers do not cast to an ordinary
(closed) enum. An open enum ends its body with `_`; every value of its backing
type is then a valid value, integers cast to it, and every `match` on it needs a
`_` arm. Only an enum without payloads can be open:

```nia continued
enum Flag: u32 {
    A,
    B,
    _,
}

fun flagValue() u32 {
    let flag: Flag = 3 as Flag;
    flag as u32
}
```

`_` must be last, has no value, and cannot be named as `Flag::_`.

Every non-unit variant is also a constructor function. Where a thin function
pointer is expected, `Event::Data` (or `.Data`) converts to one taking the
payload fields in order and returning the enum; `&Event::Data` forms it
explicitly. `&mut` cannot form a constructor pointer, unit variants are not
constructors, and constructor pointers cannot be used in constant evaluation.

```nia
enum Event {
    Data(i32),
    Resize { width: i32, height: i32 },
}

fun constructors() Event {
    let data: &fun(i32) Event = Event::Data;
    let resize: &fun(i32, i32) Event = .Resize;
    _ = data(1);
    resize(640, 480)
}
```

### Type Aliases

```nia
type Byte = u8;
type Ptr[T] = &T;
```

An alias names an existing type and may take generic parameters. It does not
create a new nominal type.

### Statics

`static` declares storage with a fixed address that lives for the whole
program. `static mut` storage is writable. Statics may appear at top level or
in a block; a block-level static is visible only in that block.

```nia
static greeting: [u8; 6] = b"hello\0";
static mut counter: i32 = 0;
static firstByte = &greeting[0];
static buffer: [u8; 64];

fun bump() i32 {
    counter += 1;
    counter
}
```

The type may be inferred from the initializer. A static without an initializer
needs a type and is zero-initialized (an `extern static` without one instead
refers to foreign storage). Initializers must be static data: literals, arithmetic on constants,
aggregates of static data, addresses of statics, of functions, and of
temporaries, and named `const` values. They cannot run code, so
`static bad = { 1 + 2 };` is an error, and they cannot read another static's
value: `static copy = target;` is an error, while a `const` can hold a value
both statics use. Where a pointer is expected, the address of another static is
taken implicitly: `static q: &i32 = target;` stores `&target`. The same holds
for every element of an aggregate, and a function named where a function
pointer is expected stores its address: `static table: [&fun(i32) i32; 1] =
[next];`.

A temporary in a static initializer, such as a string literal, a `const`, or
the operand of `&` or `&mut` that is not a static, lives as long as the
program: its address points to static data of its own. So
`static names: [&[char]; 2] = ["ab", "c"];` stores two slices of static text,
and `static scratch: &mut [i32] = &mut [0, 0];` stores a slice of writable
static storage, distinct from every other temporary. Read-only temporaries have
no address identity, and equal ones may share storage. An address in an
initializer cannot read through a pointer: `&pointer.*` is an error.

Use `static`, not `const`, when data needs an address, for example when it is
passed to foreign code.

### Constants

`const` binds a compile-time value. It has no storage of its own: `&name` on a
constant points to a temporary copy, as for any other value, and `&mut name` is
an error. The initializer is evaluated by
[constant evaluation](#constant-evaluation), and cyclic constants are errors.

```nia
const width: usize = 4;
const area: usize = width * width;

struct Config {
    width: usize,
}

const config = Config { width: 8 };
const configWidth: usize = config.width;
```

Constants may appear at top level, as
[associated constants](#associated-constants), and in blocks. There is no
`const mut` and no `const let`. Contexts that need a compile-time value, such
as array lengths, read constants, not statics.

### Local Bindings

Inside a block:

| Form | Meaning |
| --- | --- |
| `let pattern = value;` | immutable binding with storage |
| `let mut pattern = value;` | mutable binding |
| `let name: T;` / `let mut name: T;` | uninitialized storage of type `T` |
| `const name: T = value;` | compile-time value, no storage |
| `static name: T = value;` | block-scoped static storage |
| `using path;` | block-scoped import |

A `let` binding cannot be assigned and cannot be the target of `&mut`; it does
not make the pointed-to data immutable. A declaration without a type needs an
initializer. `let mut` applies to every name bound by the pattern. A type
annotation describes the value matched by the whole pattern, so
`let &x: &i32 = ptr;` is correct and `let &x: i32 = ptr;` is a type error.
Binding patterns must be [irrefutable](#patterns).

```nia
fun bindings(ptr: &i32, pair: &(i32, i32)) i32 {
    let a = 1;
    let mut b: i32 = 2;
    b += a;
    let &c = ptr;
    let &(left, right): &(i32, i32) = pair;
    let a = a + left;       // shadows the earlier `a`
    a + b + c + right
}
```

A later binding may reuse an earlier name in the same or an enclosing scope; it
shadows the earlier binding from the end of its own declaration, so its
initializer still sees the old one. Duplicate names inside one pattern or one
parameter list are errors.

Nia does not check that storage is initialized before it is read; reading
uninitialized storage is the program's responsibility.

### Attributes

An attribute is written `@[name]`, `@[name(args...)]`, or with a dotted path
`@[a.b(args...)]`, before an item, a statement, a struct or union field, or a
method in a trait or `extend` block. Arguments are expressions. `@` has no
other use; there are no `@name` expressions. Conditional, profile, and test
attributes select only whole items and statements.

| Attribute | Applies to | Effect |
| --- | --- | --- |
| `@[if condition]` | items, statements | keeps the code only when the condition holds for the target |
| `@[debug]`, `@[release]` | items, statements | keeps the code only in that build profile |
| `@[test]` | items, statements | keeps the code only in test compilations |
| `@[linkName("s")]` | bodyless `extern fun`, `extern static` without an initializer | symbol referenced |
| `@[exportName("s")]` | `extern fun` with a body, `extern static` with an initializer | symbol exported |
| `@[section("s")]` | `extern fun` with a body, `extern static` with an initializer | object-file section |
| `@[trackCaller]` | non-`extern` functions and trait methods | caller location tracking |
| `@[inlineNever]` | functions and methods with a body | never inlined into callers |
| `@[inlineAlways]` | functions and methods with a body | inlined into every direct caller, at every level |
| `@[cpuFeatures("avx2", "bmi2")]` | functions and methods with a body | enables additional instruction sets for that function |
| `@[naked]` | `extern fun` definitions | no compiler-generated prologue or epilogue |

An unrecognized attribute on a function or method, a static, a constant, or a
trait is an error. On other items (structs, unions, enums, type aliases,
`extend` blocks, and imports), on fields, and on statements an unrecognized
attribute has no effect.

#### Conditional Compilation

The condition of `@[if ...]` is a small language of its own, separate from
Nia expressions and constant evaluation. It accepts `true`, `false`, integer and
string literals, the target fact names below, `hasFeature("name")`, `not`,
`and`, `or`, `==`, `!=`, and parentheses.

| Name | Type | Meaning |
| --- | --- | --- |
| `arch` | string | CPU architecture, such as `"x86_64"` or `"aarch64"` |
| `vendor` | string | target vendor, such as `"unknown"`, `"pc"`, `"apple"` |
| `os` | string | operating system, such as `"linux"`, `"windows"`, `"macos"` |
| `env` | string | platform ABI flavor, such as `"msvc"`, or `""` |
| `endian` | string | byte order, such as `"little"` |
| `pointerWidth` | integer | pointer width in bits |

The values for each supported target are listed in
[Target Facts](platform-support.md#target-facts). The same facts are available
to ordinary code as constants in `std::builtin::target`.

`hasFeature("name")` is true when the generated code may use that CPU
feature, which depends on the [CPU level](platform-support.md#cpu-levels) the
code is built for, not on the machine compiling it. The feature names, such as
`"ssse3"`, `"avx2"`, and `"neon"`, and the level that first guarantees each are
listed there. An unknown name is an error; a feature of another architecture
is false, so a condition can name an AArch64 feature while building for
x86_64.

An item or statement may carry several `@[if ...]` attributes; it is kept only
when every one holds, exactly as if their conditions were joined with `and`.

```nia
@[if os == "linux" and arch == "x86_64"]
fun platformName() [char; 12] {
    "linux-x86_64"
}

@[if not (os == "linux" and arch == "x86_64")]
fun platformName() [char; 5] {
    "other"
}

fun wordSize() usize {
    @[if pointerWidth == 64]
    return 8;
    4
}

@[if arch == "x86_64"]
@[if hasFeature("avx2")]
fun lanes() usize {
    32
}

@[if not (arch == "x86_64" and hasFeature("avx2"))]
fun lanes() usize {
    16
}
```

The whole file must parse, so inactive code must be syntactically valid.
Inactive items and statements are otherwise ignored for that target and CPU
level, including any type or name errors inside them. Code meant for several
targets or levels is checked once for each, so `nia check` takes `--cpu` as
well.

#### Build Profiles And Tests

`@[debug]` and `@[release]` keep an item or statement only in the matching
build profile; the default profile is `debug`. An item or statement may carry
at most one profile attribute. `@[test]` keeps code only in a test
compilation, in either profile: test suites are compiled that way, other
artifacts are not. Profile and test selection is independent of target facts,
optimization level, and runtime.

#### Caller Location

Inside a `@[trackCaller]` function, `std::callerLocation()` returns the
location of the outermost call that entered the chain of tracked calls. In an
untracked function it returns the location of the `callerLocation()` call
itself. A trait implementation inherits `@[trackCaller]` from the trait method
declaration and cannot add it when the declaration lacks it. Tracked functions
cannot be converted to `&fun(...)` pointers or callable views. `callerLocation`
is usable in constant evaluation. The result is a `std::SourceLocation` with a
file identity and one-based line and column numbers (columns count Unicode
scalar values).

```nia
@[trackCaller]
fun here() std::SourceLocation {
    std::callerLocation()
}

fun report() u32 {
    let location = here();   // the location of this call
    location.line()
}
```

#### Inlining

At `-O1` and above the compiler inlines calls where it judges them
profitable, within a codegen unit and, through link-time optimization, across
units. `@[inlineNever]` keeps a function out of line at every level: no
caller receives a copy of its body, so the function stays a separate symbol
with its own frame, as cold paths, profiling, and stack measurements may
need. Calls to it are still subject to other optimizations: a call that has no
effects and whose result is known can be removed, as for any function. The
attribute takes no arguments and needs a body; on a generic function it
applies to every instance.

```nia
@[inlineNever]
fun reportOverflow(value: u64) {
    _ = value;
}
```

`@[inlineAlways]` is the opposite guarantee: no direct call to the function
remains, at every optimization level including `-O0`, `-Os`, and `-Oz`, and
whether or not link-time optimization runs. A call from another module is
inlined as well; that module's code generation does not decide it. The
attribute suits small helpers whose cost would otherwise be the call itself,
such as wrappers around [vector builtins](builtins.md#simd), and code that
should run at the same speed in debug builds. Taking the function's address is
still allowed: a call through the pointer is an ordinary call. The attribute
takes no arguments, needs a body, and applies to every instance of a generic
function. It cannot be combined with `@[inlineNever]` or `@[naked]`.

Functions marked `@[inlineAlways]` must not call each other in a cycle,
directly or through other such functions, because one call in the cycle would
have to remain; the cycle is reported when the program is built. Cycles are
found by definition, so a generic function that calls itself is a cycle even
when each call uses a different instance.

```nia
using std::builtin;

@[inlineAlways]
fun anyAbove(bytes: u8x16, limit: u8) bool {
    builtin::bitmask(bytes > builtin::splat[u8x16](limit)) != 0
}
```

The compiler checks the guarantee: if a direct call to such a function were
still present after optimization, the build fails with an internal error
rather than produce code that breaks it. Inlining makes code larger, so the
attribute is for functions that are small at each call site; the optimization
level governs every other call.

#### Function CPU Features

`@[cpuFeatures("avx2", "bmi2")]` enables the named instruction sets, and their
dependencies, for one function and its generic instances. The build's features
remain enabled. A closure inherits the features of the function that contains
it, including when the closure escapes that function.

Names are the same as those accepted by
[`hasFeature`](#conditional-compilation). The attribute requires a body and
features belonging to the artifact's architecture. Multiple occurrences add
their features together. It cannot be combined with `@[naked]`.

Conditional compilation and `std::builtin::target::hasFeature` continue to
describe the whole build; a function attribute does not change them. A runtime
query such as `std::cpu::supports(.Avx2)` tests whether the running process can
use that feature. Nia does not generate alternative implementations or choose
one automatically;
[explicit dispatch](../guides/targets.md#function-cpu-features) selects the
function to call.

Calls to the function are not checked in any build profile. Calling it on a
processor without its features can execute an illegal instruction; the caller
is responsible for dispatching correctly.

Inlining requires the callee's features to be available in the caller: the
caller's own features together with the build's. A direct call to an
`@[inlineAlways]` function with additional requirements is an error. For a
trait method the requirement is that of the implementation the call selects,
so the error is reported when that call is generated, not by `nia check`. A
call through a function pointer remains an ordinary call and may cross the
feature boundary.

#### Naked Functions

A `@[naked]` `extern fun` has a body that consists of inline assembly only. The
compiler emits no prologue, epilogue, frame, or spills, so its
[`asm`](builtins.md#inline-assembly) calls cannot have `inputs` or `outputs`.
Control must not run off the end of the assembly, because the function has no
compiled code to continue into, and the assembly refers to other symbols by
name. Naked functions serve process entry and helpers whose register contract
no calling convention describes.

## Patterns

Patterns appear in `match` arms, in `is` conditions, and in `let` and `for`
bindings. Binding positions accept only irrefutable patterns; `match` and `is`
accept all of them.

| Pattern | Matches | Irrefutable |
| --- | --- | --- |
| `_` | anything, binds nothing | yes |
| `name` | anything, binds `name` | yes |
| `mut p` | what `p` matches; every name `p` binds is mutable | if `p` is |
| `(p0, p1, ...)` | a tuple, element by element | if all elements are |
| `&p`, `&mut p` | a `&T` / `&mut T`, matching `p` against the pointee | if `p` is |
| `Name { f: p, g, .. }` | a struct by fields | if all listed fields are |
| `Name(p0, ...)` | a tuple struct | if all elements are |
| `Enum::V`, `.V` | a unit variant | no |
| `Enum::V(p, ...)`, `.V(p, ...)` | a tuple variant | no |
| `Enum::V { f: p, .. }`, `.V { ... }` | a named-field variant | no |
| `?p` | a present optional whose payload matches `p` | no |
| `null` | an empty optional | no |
| `!p` | an error-union success whose value matches `p` | no |
| `p!` | an error-union error whose value matches `p` | no |
| literal | an equal integer, `char`, or `bool` value (`0`, `'a'`, `true`) | no |
| `a..b`, `a..=b` | an integer in the half-open or inclusive range | no |
| `path::name`, `(expr)` | a value equal to a named constant or a constant expression | no |

A bare identifier always introduces a binding, whatever its spelling. To match
against a named constant or variant, use a qualified path (`Color::Red`), the
contextual form (`.Red`), or parentheses (`(limit)`).

A value pattern with an operator is written in parentheses, `(limit + 1)`.
There is no `|` pattern: `1 | 2` is an error rather than the value `3`. An arm
lists alternatives separated by commas instead, as in `0, 1 => ...`, but only
if none of them binds a name.

Struct patterns name the type. Field `x` is shorthand for `x: x`; `field: _`
ignores one field. Fields may appear in any order. All fields must be listed
unless the pattern ends with `..`, which may appear once, last. `..` exists only
in struct and named-variant patterns; tuple patterns have no rest form, and
there are no slice patterns. Unknown or repeated fields are errors.

Optional and error-union patterns nest: in a `?(E!T)` scrutinee, `?!v` matches
a present success and `?e!` a present error.

Range patterns need both endpoints, which must be compile-time integer
constants. Empty ranges are errors. Use `_` instead of an open-ended range.

```nia
struct Point {
    x: i32,
    y: i32,
}

enum Shape {
    Dot,
    Circle(i32),
    Rect { width: i32, height: i32 },
}

const limit: i32 = 100;

fun classify(value: i32) i32 {
    match value {
        0, 1 => 0,
        2..5 => 1,          // 2, 3, 4
        5..=7 => 2,         // 5, 6, 7
        (limit) => 3,
        _ => 4,
    }
}

fun area(shape: Shape) i32 {
    match shape {
        .Dot => 0,
        .Circle(r) => 3 * r * r,
        .Rect { width, height } => width * height,
    }
}

fun axis(point: Point) i32 {
    match point {
        Point { x: 0, y } => y,
        Point { x, y: 0 } => x,
        Point { x, .. } => x,
    }
}

fun nested(value: ?(u8!i32)) i32 {
    match value {
        ?!v => v,
        ?e! => e as i32,
        null => 0,
    }
}
```

In bindings, pointer and struct patterns destructure without a `match`:

```nia continued
fun swapSum(pair: &(i32, i32), point: Point) i32 {
    let &(a, b) = pair;
    let Point { x, .. } = point;
    a + b + x
}
```

### Exhaustiveness

Every `match` must be exhaustive, including one used only for its effects;
write `_ => {}` to ignore the remaining values. Exhaustiveness is computed over
nested patterns, and an error names one missing pattern. An arm that earlier
arms already cover is an error. A `match` on an open enum always needs `_`.

## Statements And Expressions

### Statements

| Statement | Form |
| --- | --- |
| Binding | `let`, `let mut`, `const`, `static` ([Local Bindings](#local-bindings)) |
| Import | `using path;` |
| Expression | `expr;` |
| Return | `return;`, `return expr;` |
| Loop control | `break;`, `continue;` |
| Cleanup | `defer expr;` |
| Loops | `for pattern in expr { }`, `while condition { }`, `loop { }` |

Statements end with `;`, except that loops, blocks, `if`, and `match` used as
statements need none. A block's final expression without `;` is its tail.

An expression statement must not silently drop a value. If the value is
neither `()` nor `never`, discard it explicitly with `_ =`:

```nia continued
fun compute() i32 {
    1
}

fun discard() {
    _ = compute();      // `compute();` would be an error
}
```

`_` only discards: it is not a value, and reading it is an error.

Assignment `place = value` and compound assignment
(`+= -= *= /= %= <<= >>= &= ^= |=`) require a writable place: a `let mut`
binding, a `static mut`, a field or element of a writable place, or an element
or pointee reached through a writable pointer or slice.

### Blocks

`{ statements tail }` is an expression. Its value is the tail expression, or
`()` when there is none. A block whose end is unreachable, for example one that
ends in a `loop` without `break`, has type `never`.

### If

```nia continued
fun grade(score: i32) char {
    if score >= 90 {
        'A'
    } else if score >= 60 {
        'B'
    } else {
        'C'
    }
}
```

The condition is a `bool`. Without `else` an `if` has type `()`, so an `if`
used as a value needs an `else`.

The branches of an `if` and the arms of a `match` have one type: the type the
context expects, or else the type of the first branch that has a type of its
own. A branch whose type can only come from its context, such as an unsuffixed
literal, takes that type wherever it is, so `if c { 1usize } else { 0 }` and
`if c { 0 } else { 1usize }` are both `usize`. When no branch has a type of its
own, such a literal gives its default. A branch with no type of its own at
all, such as `null` or an omitted `.Variant`, never gives the type, so
`if c { null } else { ?1 }` is `?i32`. A branch of type `never`, such as one
that ends in `return`, adds no type.

### Pattern Conditions

`expr is pattern` inside an `if` condition tests one refutable pattern. The
expression is evaluated once, and bindings are visible in the `then` branch
only. `mut` is part of the pattern: `if maybe is mut ?value { ... }`.

```nia continued
fun firstOrZero(maybe: ?i32) i32 {
    if maybe is ?value {
        value
    } else {
        0
    }
}
```

Conditions may be chained with `and`. Clauses run left to right and stop at the
first failure; each clause sees the bindings of earlier `is` clauses, and none
of them are visible in `else`. Plain boolean clauses may come before, between,
or after `is` clauses.

```nia continued
fun readyWidth(enabled: bool, maybe: ?Point) i32 {
    if enabled and maybe is ?p and p.x > 0 and not (p.y == 0) {
        p.x
    } else {
        0
    }
}
```

A chain that contains `is` cannot use `or`, cannot be negated
(`not value is pattern`), and cannot be split with parentheses; use `match` for
alternatives. `is` is valid only in `if` conditions.

### Match

```nia continued
fun code(shape: Shape) i32 {
    match shape {
        Shape::Dot => 0,
        Shape::Circle(_) => 1,
        _ => return -1,
    }
}
```

`match` tests arms in order and runs the first that matches; there is no
fallthrough. Arms are separated by `,`; the comma after an arm whose body is a
block may be omitted, and a trailing comma is allowed. An arm body is an
expression, a block, or one of `return`, `return expr`, `break`, `continue`,
and `defer expr`, written without `;`. The arms have one type, determined as
for the branches of an [`if`](#if). See [Patterns](#patterns) for patterns and
exhaustiveness.

### Loops

```nia
fun loops(xs: &[i32]) i32 {
    let mut total = 0;
    for &value in xs {
        total += value;
    }
    for i in 0..3 {
        total += i;
    }
    let mut n = 3;
    while n > 0 {
        n -= 1;
    }
    loop {
        if total > 100 {
            break;
        }
        total += 10;
    }
    total
}
```

Loops are statements and produce no value. `break` leaves the innermost loop
and `continue` starts its next iteration; neither takes a label or a value. A
`loop` without a reachable `break` diverges. A `break` run by a `defer` counts
as an exit; a `break` inside a nested loop or a closure body is not an exit of
the enclosing loop.

`for pattern in expr` requires `expr` to implement `Iterable`, whose `Iter`
type implements `Iterator` with the same `Item`. The loop calls `iter` once
and then `next` until it returns `null`. It uses the [built-in
traits](#built-in-traits) directly, not ordinary method lookup, so inherent
methods named `iter` or `next` do not take part. An `Iterator` is itself
`Iterable`. The loop pattern is irrefutable and takes no type annotation.

The standard library implements `Iterable` for slices (`[T]`, `&[T]`, and
`&mut [T]`, all with item `&T`) and for the ranges `a..b`, `a..=b`, and `a..`.
Arrays are iterated through a slice: `for &x in &arr[..]`. In generic code, a
slice of `T` is iterable when `T: Sized` holds. An item type may itself be an
optional or error union; fallible iteration needs no separate protocol.

### Defer

`defer expr;` registers `expr` to run when the enclosing block exits, whether by
reaching its end, `return`, `break`, `continue`, or `.?` propagation. Defers in
one block run in reverse registration order. The deferred expression must have
type `()` or `never`; discard other values with `_ =`. A block form still ends
with `;`:

```nia
fun deferred() i32 {
    let mut steps = 0;
    {
        defer steps += 1;
        defer {
            steps *= 10;
        };
    }
    steps      // 1: the block runs `steps *= 10` first, then `steps += 1`
}
```

Control flow inside a deferred expression happens when it runs, and is written
in block form, as in `defer { break; };`. `return` and `.?` leave the current
function, and `break` or `continue` target a loop that
encloses the `defer` statement. Such a jump replaces the exit that triggered the
deferred code. Nia has no exceptions, so there is no unwinding.

### Operators And Precedence

From lowest to highest precedence:

| Level | Operators | Associativity |
| --- | --- | --- |
| 1 | `=` `+=` `-=` `*=` `/=` `%=` `<<=` `>>=` `&=` `^=` `\|=` | right |
| 2 | `..` `..=` (range) | none |
| 3 | `or` | left |
| 4 | `and` | left |
| 5 | `\|` | left |
| 6 | `^` | left |
| 7 | `&` | left |
| 8 | `==` `!=` | left |
| 9 | `<` `<=` `>` `>=` | left |
| 10 | `<<` `>>` | left |
| 11 | `+` `-` | left |
| 12 | `*` `/` `%` | left |
| 13 | `as` | left |
| 14 | prefix `-` `~` `&` `&mut` `?` `!` | right |
| 15 | postfix: call `f(...)`, `[...]`, `.field`, `.0`, `.*`, `.?`, `::name`, error constructor `value!` | left |

`not` is a prefix operator whose operand extends over equality and tighter
operators: `not a == b` means `not (a == b)`, and `not a and b` means
`(not a) and b`. Comparison operators are left-associative, so `a < b < c` is
`(a < b) < c` and usually a type error.

| Operator | Meaning |
| --- | --- |
| `-x` | numeric negation |
| `~x` | bitwise complement |
| `not x` | boolean negation |
| `&x`, `&mut x` | address of a place (or of a temporary) |
| `x.*` | dereference |
| `?x`, `!x`, `x!` | optional, success, and error constructors |
| `x.?` | [propagation](#propagation) |
| `+ - * / %` | arithmetic |
| `& \| ^ << >>` | bitwise and shifts |
| `== != < <= > >=` | equality and ordering |
| `and`, `or` | short-circuit boolean operators |

There are no `&&`, `||`, or `!x` boolean operators; `!` is reserved for error
unions.

Operators on primitive types are built in. Every operator is also checked
through its [operator trait](#built-in-traits), so user types gain operators by
implementing the trait, and generic code must state the bound it uses:

```nia
fun sumOf[T](a: T, b: T) T
where T: Add[T, Output = T] {
    a + b
}
```

For a user type, `a + b` requires `A: Add[B]` and has type
`[A as Add[B]]::Output`; `a == b` requires `A: Eq[B]` and has type `bool`.

### Casts

`value as Type` converts explicitly. No other numeric or pointer conversion is
implicit. The valid casts are:

| From | To |
| --- | --- |
| any type | the same type |
| integer or floating-point type | any integer or floating-point type |
| numeric vector | numeric vector with the same lane count |
| `char` | `u32` |
| enum | any integer type |
| integer | open enum |
| pointer (`&T`, `&mut T`, `^T`, `^mut T`, `&fun`) | any pointer type |
| pointer | `usize`, `isize` |
| `usize`, `isize` | any pointer type |

`bool` does not cast to integers, integers do not cast to `char` (use
`std::builtin::charFromU32`, which returns `?char`), and integers do not cast to
closed enums. A pointer cast to or from any integer type other than `usize` or
`isize` is an error. The null pointer is `0usize as &T`.

### Calls, Fields, And Methods

`f(args)` calls a function item, function pointer, callable view, or closure.
`value.field` reads a field; `value.method(args)` calls a method resolved
statically from visible `extend` blocks (see [Methods](#methods)). When no
method matches, a field holding a function pointer or a callable view may be
called the same way.

Field access and method receivers dereference pointers automatically: if `p` is
a `&Point` or `&mut Point`, `p.x` and `p.len2()` work. Field access follows any
number of pointers; a method receiver follows one. These are the only implicit
dereferences.

`expr[...]` is an index, a range index, or an explicit generic instantiation.
It is an instantiation when `expr` names a generic function, method, or type and
the brackets hold type or constant arguments; it is indexing when `expr` is an
array, slice, pointer, or a type implementing `Index`, and the brackets hold one
expression; brackets containing `..` index a range.

### Propagation

`expr.?` unwraps an optional or error union inside a function:

- For `?T`, it yields the payload, or returns `null` from the current function,
  whose return type must be optional.
- For `E!T`, it yields the success value, or returns the error from the
  current function, whose return type must be `F!U`. When `E` and `F` are the
  same type the error is returned unchanged. Otherwise exactly one
  implementation `E: std::builtin::IntoError[F]` must apply, and its
  `intoError` converts the error. Conversions are never chained.

The operand is evaluated once, conversion happens only on the error path, and
nothing is allocated.

```nia
struct ParseError {
    code: i32,
}

struct AppError {
    code: i32,
}

extend ParseError : std::builtin::IntoError[AppError] {
    const fun intoError(self) AppError {
        AppError { code: self.code }
    }
}

fun parse(text: &[char]) ParseError!i32 {
    if text.len() == 0 {
        return ParseError { code: 1 }!;
    }
    !(text.len() as i32)
}

fun run() AppError!i32 {
    let value = parse("42").?;
    !(value * 2)
}
```

`IntoError` is declared as:

```nia
pub trait IntoError[Target] {
    @[trackCaller]
    const fun intoError(self) Target;
}
```

`intoError` tracks its caller (see [Caller Location](#caller-location)), so
inside a conversion `std::callerLocation()` is the location of the `.?` that
propagated the error, or of an explicit `intoError()` call. A conversion can
record where an error crossed into `Target`, as `std::test::Error` does for an
error propagated out of a test. During constant evaluation, conversion works
only when the selected `intoError` is a `const fun`.

## Closures

A closure is written `\` then an optional capture list, a comma-separated
parameter list, `->`, and one expression. A parameter is a name or `_`, with an
optional type, as in `\value: i32` or `\_, value`:

```nia
fun closures() i32 {
    let offset = 10;
    let mut log = 0;
    let inc = \value: i32 -> value + 1;
    let shift = \[offset] value: i32 -> value + offset;
    let record = \[&mut log] value: i32 -> {
        log.* += value;
        log.*
    };
    inc(1) + shift(2) + record(3)
}
```

The body is a single expression, which may be a block. A closure body extends
as far as possible, so nested closures group to the right; this allows
currying without parentheses.

Captures are explicit:

| Capture | Inside the body |
| --- | --- |
| `[name]` | a copy of the local `name` |
| `[&name]` | a `&T` pointer to `name` (use `.*`) |
| `[&mut name]` | a `&mut T` pointer to `name` (use `.*`) |

Each capture names an existing local or parameter; bind a computed value to a
local first. An empty capture list is omitted. A body may refer only to its
parameters, its own locals, its captures, and module-level items and statics.
Nothing is captured implicitly, including `self`: bind it to a local and
capture that. An inner closure that needs an outer parameter captures it
explicitly:

```nia
fun curried() i32 {
    let make = \x: i32, y: i32 -> \[x, y] z: i32 -> x * y + z;
    let add = make(2, 3);
    add(4)
}
```

### Parameter Inference

A parameter type may be omitted when the closure's uses in the same function
body determine it: an expected callable type where the closure is written, a
direct call of the closure, or a later use where a callable view or callable
bound is expected. A closure has no return annotation; its return type comes
from the body and that context. A closure is monomorphic, so all of its uses
must agree on its parameter types; when two uses disagree, the error names both.
A parameter type that neither the body nor any use determines must be
annotated.

The expected signature also checks the closure body. In a call to
`fun apply(callback: &Fun(A) R, ...)`, the body is checked with parameter types
`A` and expected result `R`. When `R` is an error union `E!T`, `!value` in the
body is checked against `T` and `error!` against `E`, and a `.?` inside the body
converts errors to `E` through [`IntoError`](#propagation) like any other
propagation.

Generic callees work the same way. For a generic parameter with a bound
`F: Fun(A) R`, or a parameter `&Fun(A) R` whose types mention the callee's
generic parameters, the closure body and the other arguments are inferred
together: a constructor in the closure body can determine a generic error type,
while another argument determines the success type. After inference, the
closure is checked against the instantiated bound, including its captures and
mutability. Named functions satisfy `F: Fun(A) R` bounds as well.

```nia
fun apply(callback: &Fun(i32) i32, value: i32) i32 {
    callback(value)
}

fun supply[T](supplier: &Fun() T) T {
    supplier()
}

fun inferred() i32 {
    let double = \value -> value * 2;
    let increment = \value -> value + 1;
    let direct = double(3);
    direct + apply(increment, 1) + supply(\-> 4)
}
```

### Conversion To Views And Function Pointers

A closure is a value with its own anonymous type. It converts in two ways:

- To a callable view `&Fun(...)` or `&mut Fun(...)`, either by taking the
  closure's address or by passing the closure value directly where that view is
  expected. A read-only view can be formed from any closure value, a writable
  view only from a closure in a writable place. An explicit `&closure` gives a
  read-only view; `&mut closure` gives either kind. Parameter and return types
  must match.
- To a thin `&fun(...)` pointer, only for a closure without captures. The
  conversion is automatic when that pointer type is expected; `&closure` still
  explicitly requests the same conversion.

Storing a closure-state pointer first and converting it later is not a
conversion. A closure with captures cannot become a `&fun(...)`.

```nia
fun views() i32 {
    let base = 5;
    let addBase = \[base] value: i32 -> base + value;
    let view: &Fun(i32) i32 = addBase;

    let increment = \value: i32 -> value + 1;
    let pointer: &fun(i32) i32 = increment;

    view(1) + pointer(2)
}
```

### Lifetime Of Views

Views and closure state are stack-backed. A view of a closure created in the
current function may be called and copied into local aggregates while the
closure is live, but it cannot be returned, stored through a pointer or in a
static, assigned to an outer scope, or passed to a function that stores it.
Passing it through a function pointer counts as storing it, because the callee
is unknown. The same holds for a closure whose state captures
the address of a local or temporary. A longer-lived callable needs an explicit
owner from a library.

## Constant Evaluation

Constant evaluation runs at compile time for `const` initializers, array
lengths, repeat counts, value and range patterns, const generic arguments, and
calls made from those contexts. It uses the same types and values as runtime
code: nominal structs, arrays, tuples, enums, and unions, with
target-dependent sizes taken from the [ABI](abi.md). Reads of uninitialized
storage and invalid representations are diagnosed. Calls made during constant
evaluation nest at most 256 deep; deeper recursion is an error, on every
compiler host.

`const fun` marks a function callable during constant evaluation; it is also an
ordinary runtime function. A constant context may call `const fun`s but not
ordinary `fun`s. Where a call appears decides when it runs:

```nia
const fun double(value: usize) usize {
    value * 2
}

const tableLen: usize = double(5);     // evaluated at compile time

fun runtimeDouble(value: usize) usize {
    double(value)                       // an ordinary runtime call
}
```

A `const fun` is checked when declared, whether or not it is used: every branch
must use only const-capable operations, even branches a particular call never
takes. Inside a `const fun`, `let mut` locals, loops, aggregates, and
destructuring work as at runtime, and each call has fresh locals:

```nia
const fun countUp(limit: usize) usize {
    let mut value: usize = 0;
    while value < limit {
        value += 1;
    }
    value
}

const fun shiftedSum(pair: (i32, i32)) i32 {
    let mut (x, y) = pair;
    x += 1;
    y += 1;
    x + y
}
```

Pointers in constant evaluation follow these rules:

- A pointer to a local is valid while the local is live and cannot escape the
  call in the resulting constant.
- A pointer received from the caller may be returned when its target outlives
  the callee.
- A pointer to a temporary may be passed to a nested call while the temporary
  is live. A read-only value addressed in a `const` initializer is promoted to
  storage that lasts as long as the initializer; writable promotion is an error.
- Pointers are never converted to host addresses, and integers never become
  pointers.

Constant evaluation has no callable values. Function items (including
methods), closures, thin function pointers, callable views, and enum
constructor pointers cannot be stored, passed, or called indirectly during
constant evaluation; direct calls to a `const fun` remain available. In a
`const fun`, a `for` loop requires the selected `Iterable::iter` and
`Iterator::next` implementations to be `const fun`. The standard library's
integer ranges (`a..b`, `a..=b`, `a..`) provide them; slice iteration does not,
so a loop over a slice in a `const fun` uses an index. A `&self` receiver of a
`const fun` is a read-only pointer, as at runtime.

`std::builtin::trap()` reached during constant evaluation is a compile-time
error at the call; at runtime it traps. `std::builtin::error(message)` reports
`message` as a compile-time error when it is reached. Either may appear in a
branch that a particular evaluation does not take. Which builtins are
const-only, such as `error` and `embed`, and which are constants usable in
array lengths, such as `size`, are specified in the
[builtins reference](builtins.md#control-and-compile-time-data).

```nia
const fun checkedWidth(width: i32) i32 {
    if width < 0 {
        std::builtin::error("width must not be negative");
    }
    width
}

const width: i32 = checkedWidth(4);
```

Integer arithmetic in constant evaluation follows the
[trap rules](#unchecked-operations-and-traps), reporting a compile-time error
where runtime code would trap. Each intermediate result is checked in its
concrete type, so `i32::MAX + 1 - 1` is an error. `usize` and `isize` have the
width of the artifact target, not of the compiler host.

An implementation may limit the resources a constant evaluation uses; reaching a
limit is reported as an error and never changes a result.

## Generics

Functions, structs, unions, enums, type aliases, and traits take generic
parameters in brackets after the name, and `extend` takes them after the
keyword (`extend[T] Box[T]`).

```nia
fun identity[T](x: T) T {
    x
}

struct Pair[T, U] {
    first: T,
    second: U,
}

fun length[T, N: usize](values: [T; N]) usize {
    _ = values;
    N
}

struct Buffer[N: usize] {
    data: [u8; N],
}
```

A parameter written `Name` is a type parameter. A parameter written
`Name: Type` is a const parameter, a compile-time value of that type usable in
types and expressions; array lengths use `usize` const parameters. A const
parameter's type is an integer type, `bool`, or `char`, possibly through a type
alias. Generic parameters exist only at compile time.

Within a function body, a const parameter is a lexical value binding and
shadows a same-named module constant in bare reads, array lengths, and explicit
const arguments such as `value[N]()`. A local binding may shadow the parameter
in its own scope.

Generic types are instantiated with brackets directly after the name:
`Pair[i32, bool]`, `Buffer[64]`. A generic type always takes all of its
arguments, in type positions and in constructors: `Pair[i32, bool] { .. }`,
`Wrapper[i32](1)`, `Choice[i32]::Some(1)`. Constructors do not infer them; where
the type is expected, `.{ .. }` and `.Some(1)` take the arguments from the
expected type. Calls may infer every argument or list all of them; a partial
list is an error, and `_` asks for inference in one position:

```nia continued
fun choose[T, U](value: T, other: U) T {
    _ = other;
    value
}

fun genericCalls() usize {
    let a = choose(1, true);              // all inferred
    let b = choose[i32, _](2, false);     // `U` inferred
    let c = length[_, _]([1, 2, 3]);
    _ = a + b;
    c + length([4, 5])
}
```

Type arguments can be inferred through the implicit address and slice
conversions: a value passed to `&T` or `&mut T` can determine `T`, and an
array passed to a slice parameter can determine its element type. The
completed call still checks the same addressability and mutability rules as an
explicitly typed call. The expected result type can also determine generic
arguments.

Requirements on parameters go in a `where` clause after the signature or type
header. Predicates are separated by commas, and several bounds on one parameter
are joined with `+`:

```nia
fun atMost[T, U](value: &T, limit: &U) bool
where T: Ord[U] + Eq[U], U: Sized {
    value.* < limit.* or value.* == limit.*
}
```

Generic code may use only what its bounds provide, including operators (see
[Traits](#traits)). `std::builtin::size[T]()` and `align[T]()` need
`T: Sized`. A method's generic parameters must not reuse a name declared by the
enclosing trait or `extend` block. A call to a trait method or associated
function must satisfy the method's own `where` clause after substitution,
including when the caller infers the type and constant arguments.

## Methods

An `extend` block without a trait, called an inherent block, attaches
associated functions, methods, and associated constants to a type; a block
that implements a trait is described under [Traits](#traits):

```nia
struct Vec2 {
    x: i32,
    y: i32,
}

extend Vec2 {
    const zero: Vec2 = Vec2 { x: 0, y: 0 };

    pub fun new(x: i32, y: i32) Self {
        Self { x, y }
    }

    pub fun len2(&self) i32 {
        self.x * self.x + self.y * self.y
    }

    pub fun shift(&mut self, dx: i32) {
        self.x += dx;
    }

    pub fun intoX(self) i32 {
        self.x
    }
}
```

| First parameter | Receiver passed as |
| --- | --- |
| `&self` | `&Self` |
| `&mut self` | `&mut Self` |
| `self` | `Self` by value |
| none | associated function, called as `Type::name(...)` |

`Self` names the extended type inside the block (and the implementing type
inside a trait). `extend` blocks contain `fun`, `const fun`, and `const`
members; inherent blocks cannot define associated types, and `let` members are
not allowed. An `extend` block itself has no visibility; visibility is written
on each member. A method or associated function is also reached through its
type's path, as a call or as a function item:

```nia continued
fun methods() i32 {
    let mut v = Vec2::new(3, 4);
    v.shift(1);
    let byPath = Vec2::len2(v);           // receiver passed explicitly
    let item = Vec2::len2;                // statically known, unbound method
    let f: &fun(&Vec2) i32 = Vec2::len2;  // converted by the expected type
    let view: &Fun(&Vec2) i32 = Vec2::len2;
    byPath + item(v) + f(v) + view(v) + Vec2::zero.intoX()
}
```

### Method Lookup

Method calls resolve statically; `.` dispatches dynamically only on
[trait objects](#trait-object-coercion-and-dispatch). The candidates for
`value.name(...)` are the methods named `name` whose target matches the
receiver type:

- Methods of trait implementations. They need no import, because an
  implementation is found through the packages that may declare it (see
  [Where Implementations Live](#where-implementations-live)); lookup follows the
  trait's visibility, including the restrictions on `pub(root)` and private
  traits. Calls such as `xs.len()` and loops such as `for i in 0..3` therefore
  need no `using`.
- Methods of inherent blocks, which are scoped: the private ones of the
  caller's own module, the public ones declared in the module that defines the
  receiver's nominal type, and the public ones of modules that the caller
  imports with `using` or that a module it imports
  [re-exports](#re-exports). Using a type does not bring its defining module's
  imports, or that module's inherent blocks for other types, into scope.

A method of an inherent block that accepts the call is chosen over a trait
method of the same name. Among methods of inherent blocks, the one whose
target is strictly more specific is chosen, as for
[overlapping implementations](#overlapping-implementations); two equally
specific methods make the call ambiguous, and so do methods of the same name
from two traits. In generic code, a method that a bound of a type parameter
provides is called through that bound; see [Resolution](#resolution).

An `extend` block's `where` clause limits the receivers its methods apply to.
A call on a receiver whose type matches the target but fails the clause is
reported with the requirement that does not hold, such as
`` `rev` requires `Take[Range[usize]]: DoubleEndedIterator` ``.

### Extension Targets

The target may be any visible type, including an imported one
(`extend math::Point { ... }`) and structural types such as pointers, slices,
arrays, and ranges. Generic targets declare their parameters after `extend`:

```nia
struct Box[T] {
    value: T,
}

extend[T] Box[T] {
    fun get(&self) T {
        self.value
    }

    fun swapIn[U](&self, other: U) U {
        other
    }
}

extend[T] &T {
    fun isNull(self) bool {
        self as usize == 0
    }
}

fun boxes() bool {
    let b = Box[i32] { value: 1 };
    let flag = b.swapIn[bool](true);
    let p: &fun(&Box[i32], bool) bool = Box[i32]::swapIn[bool];
    _ = p(b, flag);
    [&u8]::isNull(0usize as &u8)
}
```

A structural target is named in a path by wrapping it in brackets:
`[&u8]::isNull`, `[&[char]]::name`. This is only a path to the target's
members; it neither captures a receiver nor creates a short name.

### Contextual Receiver Inference

When a call chain starts with an omitted associated call, or contains a
generic intermediate result, the expected type of the whole chain can determine
the receiver type:

```nia
struct Builder {
    width: i32,
}

struct Product {
    width: i32,
}

extend Builder {
    fun init() Builder {
        Builder { width: 1 }
    }

    fun finish(self) Product {
        Product { width: self.width }
    }
}

fun build() i32 {
    let product: Product = .init().finish();
    product.width
}
```

This applies only when the receiver cannot be typed on its own. The candidate
methods with the requested names, from visible `extend` blocks and trait
implementations, must together identify exactly one receiver type that satisfies
the exact expected result, the arguments, and all bounds; otherwise the chain is
ambiguous and needs an annotation. The inference uses type equality, not
coercions, does not invert associated-type projections, and stays within one
expression.

## Traits

A trait declares methods, associated types, and associated constants that
implementing types provide:

```nia
trait Show {
    fun show(&self) i32;
}

trait Comparable {
    fun same(&self, other: &Self) bool;

    fun different(&self, other: &Self) bool {
        not self.same(other)
    }
}
```

A method with a body is a default; an implementation that omits it uses the
default with `Self` set to the implementing type. Trait members take no
visibility.

`extend Type : Trait { ... }` implements a trait. The block contains only
members of that trait: every required method and every associated type and
constant the trait declares, and nothing else. Inherent methods go in a plain
`extend Type { ... }` block.

```nia continued
struct Point {
    x: i32,
}

extend Point : Show {
    fun show(&self) i32 {
        self.x
    }
}

extend Point : Comparable {
    fun same(&self, other: &Point) bool {
        self.x == other.x
    }
}
```

### Supertraits

`trait Child : Parent + Other { ... }` declares supertraits. A bound
`T: Child` also makes the parent methods available, and default methods of
`Child` may call them. Implementing `Child` does not implement `Parent`; each
implementation is written separately.

```nia continued
trait Ordered : Comparable {
    fun less(&self, other: &Self) bool;
}

extend Point : Ordered {
    fun less(&self, other: &Point) bool {
        self.x < other.x
    }
}

fun distinctAndLess[T](a: &T, b: &T) bool
where T: Ordered {
    a.different(b) and a.less(b)
}
```

### Associated Types

An associated type is an output chosen by each implementation. It is projected
with the explicit form `[T as Trait]::Name`; there is no `T::Name` shorthand.
Associated types take no generic parameters and are defined only in trait
implementations.

```nia continued
trait Source {
    type Item;

    fun get(&self) [Self as Source]::Item;
}

trait Mapper[A, B] {
    type C;
    type D;

    fun map(&self, a: A, b: B) [Self as Mapper[A, B]]::C;
}

struct Counter {
    value: i32,
}

extend Counter : Source {
    type Item = i32;

    fun get(&self) i32 {
        self.value
    }
}

fun readAny[T](source: &T) [T as Source]::Item
where T: Source {
    source.get()
}
```

A bound may fix associated types after the positional trait arguments:
`T: Add[T, Output = T]`, `T: Mapper[i32, bool, C = i32, D = bool]`. Each name
must be an associated type of the trait and may be bound once. The binding is
part of that bound, not a separate equality.

```nia continued
fun mapped[T](value: &T) i32
where T: Mapper[i32, bool, C = i32, D = bool] {
    value.map(1, true)
}
```

A plain name binds only the trait's own associated types. An associated type of
a supertrait is bound with a projection key naming that supertrait:
`I: DoubleEndedIterator[[Self as Iterator]::Item = &T]` bounds `I` by
`DoubleEndedIterator` and fixes the `Item` it has as an `Iterator`, the same as
`I: DoubleEndedIterator + Iterator[Item = &T]`. The named trait must be a
supertrait of the bound, directly or through others. A supertrait list entry
binds only its own trait's associated types; another trait's are bound on a
separate entry, as in `trait A : B + C[Name = T]`.

```nia continued
trait Ranked : Source {}

fun readRanked[T](source: &T) i32
where T: Ranked[[Self as Source]::Item = i32] {
    source.get()
}
```

### Associated Constants

A trait declares `const name: Type;` without a value, and each implementation
supplies `const name: Type = value;`. Inherent `extend` blocks may also define
associated constants. They are read as `Type::name`; in generic code, where
the implementing type is a parameter, use the projection form
`[T as Lanes]::count`.

In a generic type argument list the declared parameter determines how
to read a projection. For example, in `Buffer[[T as Lanes]::count]` the
parameter of `Buffer` is a `usize` constant, so the projection selects an
associated constant. In a type parameter position the same syntax selects
an associated type.

```nia continued
trait Lanes {
    const count: usize;
}

extend Point : Lanes {
    const count: usize = 1;
}
```

### Resolution

In generic code a trait method call is resolved through the bound that
provides it; for a concrete instantiation the selected implementation supplies
the body and the associated types.

### Where Implementations Live

An implementation `extend[P, ...] T0 : Trait[T1, ..., Tn]` may be declared in
the package that defines `Trait`, or in a package that owns one of the types
`T0` to `Tn`: the extended type or a trait argument. A package owns:

- the structs, unions, and enums it defines;
- `&T` and `&mut T` when it owns `T`, since a pointer owns nothing of its own;
- a trait object when it defines the trait.

std owns the primitive types. Other structural types, such as slices, arrays,
tuples, optionals, and error unions, belong to no package. In a package that
does not define the trait, no type that could be any type, a type parameter or
a pointer to one, may come before the first type the package owns; inside
another type, as in `Box[T]` or `[T]`, a parameter is covered and allowed.

```nia ignore
// In a package that defines `AppError`:
extend json::Error : IntoError[AppError] { ... }      // allowed: AppError is local
extend[T] Box[T] : Convert[AppError] { ... }          // allowed: T is covered
extend[T] T : Convert[AppError] { ... }               // rejected: T comes first
```

The rule lets an implementation be found without importing it: proving
`T0: Trait[T1, ..., Tn]` searches the trait's package and the packages that own
its types, whatever the proving module's `using` declarations are. It also keeps
packages that do not depend on each other from implementing the same goal:
another package could own the type an uncovered parameter stands for. An
executable or test tree is a package of its own for this rule, so it implements
traits for the types and traits it defines.

### Overlapping Implementations

Two implementations of a trait overlap when some type and const-argument
combination matches both headers. A header is strictly more specific than
another when every combination it matches also matches the other, but not the
reverse; the more specific implementation then specializes the general one and
is selected for the types it matches. Declaration order does not affect
selection. Two unconditional implementations with the same header are an
error. Conditional implementations are filtered by their `where` clauses, and
several applicable implementations without a unique most specific one make a
use ambiguous. User implementations may not overlap the implementations the
language provides for primitive and structural types, such as equality on
pointers.

### Trait Object Coercion And Dispatch

A pointer to a concrete type converts to a trait object pointer (`&Trait`,
`&mut Trait`, `&Trait[Item = i32]`) when the type implements the trait with
matching associated-type bindings. A value converts too: its address is taken
implicitly as described under [Pointers](#pointers), and `&mut Trait` needs a
writable place. Calls through a trait object dispatch dynamically.

A trait can be used as an object only when every method takes `&self` or
`&mut self`, has no generic parameters of its own, and mentions `Self` only in
its receiver; the trait declares no associated constants; and every associated
type that a method signature uses is bound in the object type. Built-in traits
cannot be used as objects.

```nia continued
fun total(source: &Source[Item = i32]) i32 {
    source.get()
}

fun dispatch() i32 {
    let counter = Counter { value: 3 };
    total(counter)
}
```

A trait object converts to an object of a declared supertrait with the same
mutability. If the target binds associated types, the source must carry the
same bindings. A plain name binds only the trait's own associated types;
associated types of a supertrait are bound with projection keys, as in
`&Child[[Self as A]::Item = i32, [Self as B]::Item = usize]`. A key must name
the object's trait or one of its supertraits.

```nia continued
trait Parent {}
trait Child : Parent {}

fun accept(parent: &Parent) {
    _ = parent;
}

fun forward(child: &Child) {
    accept(child)
}
```

### Built-In Traits

The language gives these traits fixed meanings. They are declared in
`std::builtin`. All except `IntoError` are visible by name in every module
without an import; that one is written `std::builtin::IntoError` or imported.
They are implemented with ordinary `extend Type : Trait` blocks, which must
match the std declaration as any trait implementation matches its trait. Their
method names are fixed.

Operator traits. Binary operators take both operands by value:

| Expression | Trait | Method | Result |
| --- | --- | --- | --- |
| `a + b` | `Add[Rhs]` | `add(self, rhs: Rhs)` | `Output` |
| `a - b` | `Sub[Rhs]` | `sub` | `Output` |
| `a * b` | `Mul[Rhs]` | `mul` | `Output` |
| `a / b` | `Div[Rhs]` | `div` | `Output` |
| `a % b` | `Rem[Rhs]` | `rem` | `Output` |
| `a & b` | `BitAnd[Rhs]` | `bitAnd` | `Output` |
| `a \| b` | `BitOr[Rhs]` | `bitOr` | `Output` |
| `a ^ b` | `BitXor[Rhs]` | `bitXor` | `Output` |
| `a << b` | `Shl[Rhs]` | `shl` | `Output` |
| `a >> b` | `Shr[Rhs]` | `shr` | `Output` |
| `-a` | `Neg` | `neg(self)` | `Output` |
| `~a` | `BitNot` | `bitNot(self)` | `Output` |
| `not a` | `Not` | `logicalNot(self)` | `bool` |
| `a == b`, `a != b` | `Eq[Rhs]` | `eq(self, rhs: Rhs)`, `ne` | `bool` |
| `a < b`, `<=`, `>`, `>=` | `Ord[Rhs]` | `lt`, `le`, `gt`, `ge` | `bool` |

```nia
struct Meters {
    value: i32,
}

extend Meters : Add[Meters] {
    type Output = Meters;

    fun add(self, rhs: Meters) Meters {
        Meters { value: self.value + rhs.value }
    }
}

extend Meters : Eq[Meters] {
    fun eq(self, rhs: Meters) bool {
        self.value == rhs.value
    }

    fun ne(self, rhs: Meters) bool {
        self.value != rhs.value
    }
}

fun sameLength(a: Meters, b: Meters) bool {
    a + b == b + a
}
```

Place traits:

```nia
trait Deref {
    type Target;
    fun deref(&self) &[Self as Deref]::Target;
}

trait DerefMut : Deref {
    type Target;
    fun derefMut(&mut self) &mut [Self as DerefMut]::Target;
}

trait Index[R] {
    type Output;
    fun index(&self, index: R) &[Self as Index[R]]::Output;
}

trait IndexMut[R] : Index[R] {
    type Output;
    fun indexMut(&mut self, index: R) &mut [Self as IndexMut[R]]::Output;
}

trait Slice[R] {
    type Output;
    fun slice(&self, range: R) [Self as Slice[R]]::Output;
}

trait SliceMut[R] : Slice[R] {
    type Output;
    fun sliceMut(&mut self, range: R) [Self as SliceMut[R]]::Output;
}
```

`value.*` uses `Deref`/`DerefMut` for non-pointer types, `value[i]` uses
`Index`/`IndexMut`, and `&value[range]` uses `Slice`/`SliceMut`. The mutable
traits declare their own associated type, so an implementation defines it in
both blocks. For arrays, pointers, and slices the built-in implementations take
integer indexes and ranges with `usize` bounds.

Other built-in traits:

| Trait | Meaning |
| --- | --- |
| `Sized` | the type has a known size; required by `size[T]()` and `align[T]()` |
| `Unsized` | marker for types without a fixed size |
| `Iterable`, `Iterator` | the [`for` loop](#loops) protocol (below) |
| `IntoError[Target]` | error conversion for [`.?`](#propagation) |
| `Simd`, `SimdMask` | implemented by the [SIMD vector types](#simd-vector-types); see [builtins](builtins.md#simd) |

`std::builtin::Len`, which provides `len()` for arrays and slices, is an
ordinary trait with no meaning to the language; see
[Built-In Methods](builtins.md#built-in-methods).

```nia
trait Iterable {
    type Item;
    type Iter;
    fun iter(&self) [Self as Iterable]::Iter;
}

trait Iterator {
    type Item;
    fun next(&mut self) ?[Self as Iterator]::Item;
}
```

## Modules And Visibility

Each `.nia` file is one module. The modules form trees: the root of a tree is
the file a command compiles directly, or the `path` of a package's library,
executable, or test in its [manifest](manifest.md). Modules are loaded
explicitly: `module name;` declares a child module of the current one, and
`using` only opens names that the module graph already contains; it never
discovers files.

```nia ignore
module math;            // private child module
pub module geometry;    // child module that is part of this module's public surface
```

A child of a tree's root file is the file `name.nia` in the root's directory. A
child of any other module `parent.nia` is `parent/name.nia`, in a directory
named after its parent: the child `shapes` of `geometry.nia` is
`geometry/shapes.nia`. The chapter [Modules](../learn/modules.md) shows a
complete layout.

### Paths

Paths separate segments with `::`. These roots have fixed meanings:

| Root | Names |
| --- | --- |
| `root` | the root of the module tree that contains the current module |
| `std` | the standard library |
| `self` | the current module |
| `super` | the parent module |

`root`, `self`, and `super` are keywords; `root` and `super` name modules and
are not values. `std` is the package name of the standard library. Other
package names are the dependency names of the package's
[manifest](manifest.md#dependency-tables), and a package's own executables and
tests reach its library by the package name. When a single file is compiled,
`--module name=path` maps a package name to a source root. A path that starts
with a declared child module's name starts at that child, in any module
including a package's root: after `module util;`, `util::Point` and
`self::util::Point` are the same type. A child declaration shadows a package of
the same name.

A source file belongs to exactly one module tree. Two trees that declare a
child mapping to the same file are an error; one tree keeps the declaration and
the other reaches the module through the keeping tree's package name.

### Using

`using` brings a module, item, or enum variant into scope. At top level it is
visible in the whole file; in a block, only in that block.

```nia ignore
using std::process;                       // a module
using root::math as m;                    // renamed
using math::add;                          // one item
using math::{add, sub as minus};          // a group with renames
using math::*;                            // the module's public surface
using palette::Color::Red;                // one enum variant
using palette::Color::*;                  // every variant
using {math, palette::Color};             // a group of paths
using root::a::{b::c::f, d::{g, h::Kind::*}};   // nested groups
```

`using module::*` imports every public item of the module, its public child
modules, and everything it re-exports. `using Enum::*` imports every variant.
Importing the same name twice into one namespace and scope is an error,
whether by name or by wildcard. Imported items enter the namespace of their
kind: functions, statics, constants, and enum variants are values; structs,
unions, enums, traits, and type aliases are types. Modules have a namespace
of their own, so a selected name imports everything it names: after `pub
module parse;` and `pub using parse::parse;` in `text`, `using text::parse;`
brings in both the module and the function, and the call `parse(input)` and
the path `parse::Error` both resolve.

### Re-Exports

`pub using` at module top level makes the selected names part of the current
module's public surface. It accepts the same forms as `using`. Users may then
reach an item through the re-exporting module (`facade::add`), or through a
re-exported module (`facade::impl::add`) when that module is itself visible to
them. Re-exports may chain.

A re-export never widens access. A name reached through a re-export is visible
only where the re-export and the name are both visible, and along a chain every
link's restriction applies: after `pub(root) using impl::add;`, a later
`pub using` of that `add` still stops at the module tree. When a name can be
reached by more than one route, it is visible wherever any route allows.

```nia ignore
// facade.nia
using root::impl;
pub using impl;                  // the module itself
pub using impl::{frob as run};   // one item, renamed
pub using impl::Color::*;        // every variant
```

Re-exporting a module also re-exports the `extend` blocks it declares. A
library that keeps a type's methods in a different file from the type
re-exports that file's module from its facade, so callers that import the
facade or the type see the methods. Declaring the module `pub module` is not
enough on its own, and a module's private `using` declarations never reach
its importers. The module may stay private: re-exporting it publishes its
methods under the re-export's visibility, but callers still cannot name the
module itself:

```nia ignore
// geometry.nia: Point is declared in types.nia, its methods in methods.nia
module types;
module methods;
using root::geometry::types;
using root::geometry::methods;
pub using types::Point;
pub using methods;               // callers of `geometry` see Point's methods
```

### Visibility

Items are private to their module unless marked:

| Modifier | Visible to |
| --- | --- |
| none | the declaring module |
| `pub(super)` | the parent module and its descendants |
| `pub(root)` | every module in the current module tree |
| `pub` | every module that can name it |

Visibility applies to `module`, `using` (re-export), `fun`, `const fun`,
`extern fun`, `struct`, `union`, `enum`, `trait`, `type`, `static`,
`extern static`, and `const` items, and to `fun` and `const` members of
`extend` blocks. Fields, trait members, and associated type definitions take
no visibility. Statements cannot be `pub`.

## Unchecked Operations And Traps

Nia leaves some operations unchecked and traps on others. A trap terminates the
program through the target's trap instruction; during constant evaluation the
same condition is a compile-time error.

Unchecked: the program must guarantee validity, and violating it is undefined.

- Pointer indexing, and slicing a pointer base with an explicit range: a
  pointer carries no length.
- Dereferencing a pointer, including one produced by a cast or from an integer.
- Reading a union field other than the one last written.
- Reading uninitialized storage (`let x: T;`).
- Letting a pointer outlive the storage it points to, other than in the direct
  cases that are rejected (see
  [Addresses Of A Call's Storage](#addresses-of-a-calls-storage)).

Trapping at runtime:

| Operation | Traps when |
| --- | --- |
| integer `+`, `-`, `*`, unary `-` | the mathematical result does not fit the type |
| integer `/`, `%` | the divisor is zero, or a signed operation is `MIN / -1` or `MIN % -1` |
| `<<`, `>>` | the count is negative or at least the bit width of the left operand |
| `<<` | the shifted result does not fit the type |
| array or slice index `a[i]` | `i` is not below the length |
| array or slice range `&a[s..e]`, `&a[s..=e]` | the end passes the length, or `s` passes the end |
| `std::builtin::extract`, `insert` | the lane index is out of range |
| `std::builtin::trap()` | always |
| `std::trap::assert(c)` | `c` is false |
| `std::trap::fail`, `std::trap::unreachable` | always |

Arithmetic that is meant to keep the low bits of a result, as hashes do, uses
the wrapping and truncating forms in
[`std::builtin`](builtins.md#wrapping-arithmetic) instead of trapping.

Right shift is arithmetic for signed left operands and logical for unsigned
ones; the count's type affects neither the result type nor the mode. For
integer vectors each rule applies per lane, and any failing lane traps the
whole operation. Floating-point arithmetic follows IEEE-754 and never traps.

In a debug build of an executable, a trap first writes one line to standard
error naming what failed, the operation's type and operands, and where:

```text
nia: src/main.nia:12:9: integer overflow: 250 + 10 does not fit in u8
nia: src/scan.nia:40:17: integer overflow in lane 5 of u8x16: 200 + 100 does not fit in u8
nia: src/table.nia:7:13: division by zero: 7 / 0 in i32
nia: src/parse.nia:31:20: index 5 is out of bounds for length 3
```

Inside a `@[trackCaller]` function the location is the tracked call site, as
for `std::callerLocation()`. The program then traps exactly as it would
without the report. A release build, an object or library compiled on its own,
a `--runtime bare` program, and the runtime itself trap without a report.

The functions of `std::trap` trap on purpose, at a state the program's code
rules out, and write their own report in every profile and with every runtime:
the call site, as `std::callerLocation()` gives it, and a message, either
`assertion failed`, the formatted template of `fail`, or
`entered unreachable code`. A program writes at most one report: a failure
while a report is being written, on any thread, traps without one, and so does
the trap that ends a `std::trap` report.
