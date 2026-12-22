# Command-Line Reference

The `nia` command creates packages, builds them, formats source files, and
runs the compiler directly on source files. This page describes each command,
the options they share, and the output formats of `nia build`.
`nia help <command>` lists every option of a command, and
`nia help emit --<kind>` those of one emit kind.

## Commands

| Command | What it does |
| --- | --- |
| `nia new <path>` | Creates a package or workspace from a template; see [Packages](../guides/packages.md#creating-a-package). |
| `nia init [path]` | Creates the same template in an existing directory without replacing files. |
| `nia add <name>` | Adds a path, Git, or registry dependency to the package manifest. |
| `nia build [step]` | Builds the package: runs the named step, or the default step. |
| `nia update [name ...]` | Refreshes Git revisions and registry versions in `nia.lock`. |
| `nia clean` | Removes build outputs and caches, keeping fetched dependencies. |
| `nia check <path>` | Type-checks a source file or a library package without producing output. |
| `nia fmt <file>` | Prints a formatted file. Use `--check` or `--write` for files or directories. |
| `nia emit --<kind> <path>` | Prints an intermediate form of a program, or writes object files or an executable. |
| `nia help [command]` | Shows the options of a command. |

`nia build`, `nia update`, `nia clean`, and `nia add` search upward from the
current directory for the package or workspace, or start at `--root <dir>`.

## Options

These options apply to every command and may appear before or after it:

| Option | Effect |
| --- | --- |
| `-O0` … `-O3`, `-Os`, `-Oz`, `-O` | Optimization level; `-O` means `-O2`. |
| `--debug`, `--release`, `--profile <debug\|release>` | Build profile, `debug` by default. The default optimization is `-O0` for `debug` and `-O2` for `release`. |
| `--target <name>` | Generate code for a [supported target](platform-support.md#targets) instead of the host. |
| `--diagnostics-format <text\|json>` | Human-readable or machine-readable diagnostics. |
| `--timings[=summary\|detail]`, `--timings-format <text\|json>`, `--timing-trace <off\|events>` | Compiler timing reports. |
| `--resource-root <path>` | Use the standard library and runtime from this resource directory, the one that holds `std/` and `runtime/`. |
| `-h`, `--help` | Show the help of the command. |
| `-V`, `--version` | Print the compiler version. |

An option that takes a value accepts `--option value` and `--option=value`; a
short option also accepts `-jvalue` and `-j=value`. The argument after an
option that takes a value is always that value, even when it starts with `-`,
and an empty value is an error. When an option is repeated, the last value
wins. `-M`, `-p`, `-L`, `-l`, `--link-arg`, `--rpath`, and `--member`
accumulate instead. `--` ends the options, so later arguments are taken
literally. `nia build` passes them to a run step's program instead (see
[`nia build`](#nia-build)).

| Exit status | Meaning |
| --- | --- |
| `0` | success |
| `1` | a failed check, build, test, or format |
| `2` | a malformed command line |

## `nia new` And `nia init`

```text
nia new <path> [--lib | --exe] [--name <name>]
nia new <path> --workspace [--member <name> ...]
nia init [path] [same options]
```

`nia new` creates the directory and fails if it already exists. `nia init`
fills an existing directory, the current one by default. It keeps an existing
`.gitignore`, and it fails without writing anything when the directory already
has a `nia.toml` or any other file the template would create.

| Option | Effect |
| --- | --- |
| `--lib` | a library and its tests, without an executable |
| `--exe` | an executable and its tests, without a library |
| `--name <name>` | the package name instead of the directory name; with `--workspace`, the name of the one member created, and not allowed together with `--member` |
| `--workspace` | a workspace root with members under `packages/` |
| `--member <name>` | a workspace member; repeat it for several. Without it, one member named after the workspace |

Without `--lib` or `--exe`, or with both, the package has a library, an
executable, and tests. A package name is a Nia identifier of at most 128
bytes.

Run inside a workspace, either command creates a member: it inherits the
workspace's `[workspace.package]` fields, and its path is added to `members`
unless a member pattern already covers it.

## `nia add`

```text
nia add <name> --path <dir>
nia add <name> --git <url> [--rev <commit> | --tag <tag> | --branch <branch>]
nia add <name> --registry <registry> --package <namespace/name> --version <requirement>
```

Adds one dependency to the manifest of the package found from the current
directory. `--scope <runtime|dev|build|optional|lazy>` picks the dependency
table, `[dependencies]` (`runtime`) by default. At a virtual workspace root,
`--root <dir>` selects the member whose manifest is edited. The name must not
be declared in any of the package's dependency tables yet, and a path
dependency must already be a valid package. `--rev` takes a full commit hash.
The [manifest reference](manifest.md#dependency-tables) describes each source.

## `nia update` And `nia clean`

`nia update` re-resolves every Git selector and registry requirement and
writes the results to `nia.lock`. With names, `nia update json regex`, only
those dependencies are refreshed; each must be a locked Git or registry
dependency. It reports Git revision changes and registry version changes
separately. A workspace shares one `nia.lock`, so running it in any member
updates the dependencies of every member.

`nia clean` removes `build/out/`, `build/cache/`, and `build/tmp/`, keeping
fetched dependencies. Run inside a workspace member, it removes that member's
outputs and the workspace's shared cache and temporary files. It fails outside
a package.

## `nia check` And `nia emit`

`nia check` and `nia emit` run the compiler on one module tree without a build
graph. The path is a source file, or a directory that holds a `main.nia` or a
`nia.toml` with a `[library]` path; that file roots the tree, and its child
modules are found beside it.

`nia check` checks every function, method, and global of the tree, whether or
not anything calls it; a generic function or a trait's default method is
checked once against its parameters. Dependencies are checked as far as the
tree uses them. `nia emit` compiles only what the entry reaches.

Only `nia check` warns about unused imports, because only it sees every call:
an import is unused when no path names it and no extension method a checked
call resolves to is visible through it. Of two imports that make the same
methods visible, the first is reported, so removing every reported import
keeps the tree compiling. A module with errors gets no such warning.

```sh
nia check lib/root.nia
nia emit --llvm src/main.nia
nia emit --exe src/main.nia -o hello
```

These commands do not read the dependencies in `nia.toml`. When the source
file lies inside a package that declares a `[library]`, the package's own name
opens that library, as it does under `nia build`. Any other package name the
code imports is mapped with `-M <name>=<path>`, where `<path>` is a source
file or a package directory:

```sh
nia check src/main.nia --runtime freestanding
nia check src/main.nia --runtime freestanding -M json=../json
```

Inside a package, `nia build` is usually simpler: it checks and builds every
artifact with its dependencies.

`emit` takes one kind:

| Kind | Output |
| --- | --- |
| `--tokens`, `--ast` | prints the source tokens or the syntax tree |
| `--checked`, `--backend`, `--llvm` | prints the checked program, the optimized backend IR, or the LLVM IR |
| `--obj` | writes one native object file per codegen unit into `--out-dir <dir>`, including the [compiler support routines](abi.md#compiler-support-routines) |
| `--exe` | writes a freestanding executable to `-o <file>`, or without `-o` next to the source file, as `main` (`main.exe` on Windows) for `main.nia` |

Each option below is accepted by `nia check` and by the emit kinds listed:

| Option | Emit kinds | Effect |
| --- | --- | --- |
| `-M, --module <name=path>` | all | Map a package name for `using`; repeatable. |
| `--runtime <bare\|freestanding>` | all but `--tokens` and `--ast` | `bare` (the default) checks the tree with no entry point; `freestanding` also checks the standard `main` entry and the runtime that calls it. `--exe` accepts only `freestanding`, its default. |
| `--cpu <level>` | all but `--tokens` and `--ast` | Select a [CPU level](platform-support.md#cpu-levels): it decides which [`hasFeature`](language.md#conditional-compilation) conditions hold and which instructions generated code uses. |
| `--opt-report` | `--backend`, `--llvm`, `--obj`, `--exe` | Print the optimization report to stderr. |
| `--cache-dir <path>` | `check`, `--obj`, `--exe` | Reuse compiler products from this directory. A matching executable action can restore its output before code generation. Requesting `--opt-report` runs the optimizer. |

`--exe` also accepts the linking options: `-L <dir>` (`--library-path`) and
`-l <name>` (`--library`) for native libraries, `--link-arg <arg>`,
`--lto <off|thin|full>`, `--linker <program>` and `--linker-flavor <flavor>`
to replace LLD, and on Linux `--executable <static-pie|static|dynamic>`,
`--interpreter <path>`, and `--rpath <path>`.
[C interop](../guides/c-interop.md#linking-a-c-library) shows them in use.

An executable is compiled as several codegen units, which build in parallel
and are cached separately. Without `--lto`, an executable built at `-O1` or
above links them with ThinLTO, so a call into another unit can still be
inlined; at `-O0` the units are linked as they are. `--lto off` links them
without cross-unit optimization at any level, and `--lto full` merges them into
one unit before optimizing, which takes longer to build and can produce smaller
output. Build scripts choose the same way with `withLto`; an artifact that
does not call it follows this rule.

### Experimental native libraries

Use the same compiler executable for both sides. Define an ordinary Nia
function in `math.nia`.

```nia
pub fun add(x: i32, y: i32) i32 { x + y }
```

Describe the closed boundary in `exports.toml`.

```toml
publisher = "example"
name = "math"
series = "stable"
linkage = "shared"
exports = ["add"]
```

```sh
nia emit --obj math.nia --release --publish-library exports.toml --out-dir dist
nia check client.nia -M math=dist/interface.nialib
nia emit --exe client.nia -M math=dist/interface.nialib -o app
```

Choose a new output directory. Publication requires `--runtime bare` and
`--cpu baseline`, the defaults for `emit --obj`. It rejects `--cpu native`
even on the build host. Omit `--opt-report` when publishing.
The library index, client requirements and native query must agree on the
target's baseline CPU, features, minimum OS where specified, and startup
mode. Regenerate experimental packages and client requirements together
when their format changes.
Checking a client requires only the index. Linking with `-M` requires
the native files alongside the index.
On Windows, Nia supplies stack probes for large frames in the final
executable or DLL, including frames in linked static libraries. A host
linking a static archive outside Nia must resolve any `__chkstk` calls.
Explicit external services such as a host allocator must be provided at
the final link. If a shared library is missing one, publication reports
the linker failure (`E0701`) and leaves the output directory uninstalled.

* With `linkage = "static"`, publication writes a native archive. The linker
  copies the required code into the executable. Each library keeps its
  internal Nia definitions private to its own linkage unit. Updating the
  library requires relinking. ELF and Mach-O targets use `.a` archives. COFF
  targets use a static `.lib` archive with the `lib` prefix. When publishing a
  library that calls another native Nia library, map that dependency with
  `-M <alias>=<index>` during publication. The publisher bundles the verified
  dependency package and its recorded requirements. A source-free consumer
  maps the top-level library, and Nia resolves and links its recorded static
  dependency closure. A dependency reached by several routes is linked
  once. Keep every bundled copy intact, even if you map the same dependency
  directly. Nia checks each index and verifies all required artifact copies
  before linking. Conflicting releases of one library identity are rejected.
  A package may have up to 256 direct dependencies. Keep paths within
  32 dependency edges and the total traversal within 65,536 edge visits,
  counting repeated branches. Publishing a wrapper adds a level.
* With `linkage = "shared"`, publication writes a shared image and, on
  Windows, a separate import library. Its `.lib` file has no `lib` prefix,
  while the static archive does. The index records which role applies. Use
  `-M <alias>=<index>` when publishing a shared library that calls another
  Nia library. Keep its `dependencies/` tree with the index when moving the
  package. The client only needs to map the top-level index.

Install each required shared image beside the executable in a trusted
directory, keeping the published filenames. For example, if a shared
`wrapper` calls a shared `leaf`, install both images, including the image
from `wrapper/dependencies/<identity-hash>/`. The compiler verifies the
package at link time and leaves installation to the distributor. Windows
uses the application directory for this layout. Linux images use
`$ORIGIN` and macOS images use `@loader_path`. Native loader rules and
environment overrides still apply. A missing image or query symbol can
prevent startup.

The client can use `using math;` and call `math::add(1, 2)`. Each entry
checks its own complete signature before caching the native pointer. An
incompatible call traps. Use `math::isCompatible()` to check all entries
in the imported index in a single query. This records all queried exports
as client requirements. Replacing a shared image takes effect
on the next start. The compiler checks index integrity on import and verifies
the native artifact digests before linking. Distribution and installation must
authenticate the publisher separately.

Closed exports can include thin Nia function pointers and non-variadic C
function pointers. Their calling convention is preserved in the index and in
the generated source-free binding. Callback parameter and result types are
checked against the supported C value subset when the callback uses the C
convention. Error unions are valid Nia callback results and retain their error
and success types. Callback retention, effects, ownership and cross-compiler
compatibility are not part of this experimental contract.

#### Loading a plugin

Use `--plugin` with a shared library index to choose the image at runtime.
Both checking and building the client need only the index. The compiler
does not link the provider into the client. A module name and a library
series may each be mapped only once across `-M` and `--plugin`.

```sh
nia check client.nia --plugin math=dist/interface.nialib
nia emit --exe client.nia --plugin math=dist/interface.nialib -o app
```

The generated module provides `load(path: &[u8]) std::plugin::LoadError!()`.
For example, a client can take the trusted absolute image path as its first
argument.

```nia
using math;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let path = match init.args().get(1) {
        ?value => value,
        null => return process::ExitCode(1)!,
    };
    match math::load(path.bytes()) {
        !_ => {},
        _ => return process::ExitCode(2)!,
    }
    process::ExitCode(math::add(1, 2))!
}
```

Authenticate the file and its dependencies before calling `load`. Opening a
native image can run constructors before Nia checks its contract. Use a
drive-absolute UTF-8 path on Windows or a path starting with `/` on Unix.
Install the plugin's required shared images beside the plugin, keeping their
published names. The plugin directory may be separate from the executable
and working directories. Loader settings and already loaded images may
affect dependency selection. Nia checks the required native exports in the
resolved dependency chain before marking the plugin ready. Every returned
function address must belong to the image containing the query. A provider
can call a dependency through a local wrapper. The check cannot verify the
code or calling convention at an address. Keep the graph
acyclic and within 32 dependency levels and 65,536 visits per query, counting
each path to a shared dependency.
Linux clients require a dynamic executable and glibc. The compiler adds
`-ldl` and `-lc`. For cross builds, supply the target library paths with `-L`.

| Load error | Meaning |
| --- | --- |
| `InvalidPath` | Empty, relative, too long, contains NUL or fails Windows path conversion |
| `OpenFailed` | The OS could not load the image or its dependencies |
| `MissingQuery` | The selected image lacks the expected query entry |
| `Incompatible` | Contract validation failed, a slot could not be attributed to the query image, or dependency traversal exceeded its limits |
| `Busy` | A concurrent or reentrant load is in progress |
| `AlreadyLoaded` | This binding already has a compatible image |

Calling or referencing `math::load` records every native export in the index
as a client requirement, including entries the client never calls directly.
The loader requests all of them together. A state check alone adds no
requirements.

After a failed attempt the binding can retry. `math::isCompatible()` stays
false until the full table is ready. Calling an export before then traps.
Success pins the image until process exit. To change images, restart the
program and pass a different path.

#### Client-side generic templates

Select generic functions separately from native exports. For a library
containing only templates, use an interface index. For example, given
`pub fun choose[T](a: T, b: T) T { a }` in `data.nia`, use this manifest.

```toml
publisher = "example"
name = "data"
series = "stable"
linkage = "interface"
templates = ["choose"]
```

```sh
nia emit --obj data.nia --publish-library exports.toml --out-dir data-dist
nia emit --exe client.nia -M data=data-dist/interface.nialib -o app
```

The client can call `data::choose[Client](a, b)` with a type defined in
the client. The index is the only file required for this delivery mode.
For `static` or `shared` linkage, include at least one closed function
in `exports` and optionally list client templates in `templates`.
Templates are specialized at client compile time. Rebuild clients to pick
up a changed template, including clients that use `--plugin`.

Templates currently accept public generic runtime functions without
attributes. Binders can be types or `usize` constants. Each `where`
predicate can combine builtin traits and associated type equalities, as
in `where T: Sized + Add[T, Output = T]`. Parameter and result types can use supported
scalars, type parameters, tuples, arrays, public named structs and public
closed enums. Array lengths can combine
`usize` literals and const parameters with `std::builtin::size`,
`std::builtin::align` and the arithmetic operators `+`, `-`, `*`, `/` and `%`.
For example, `[u8; std::builtin::size[T]() + 1]` uses the client's layout
for `T` when instantiated.

Function bodies and nested blocks can use initialized `let` and `let mut`
bindings, unit statements and explicit discards (`_ = expr;`). A function
can use a tail expression or return early from a nested block. Unit
blocks can omit the tail. A bare `return;` exits a unit function.
You can assign to a mutable local or its fields, tuple elements and
array elements with `=`, `+=`, `-=`, `*=`, `/=` and `%=`. For example,
`pub fun replace[T](x:T,y:T) T { let mut value=x; value=y; value }`
returns the new value. Ordinary parameters and pattern bindings are
read-only in templates. Global stores and explicit pointer dereferences
are unsupported. A template can use the same
layout queries and `usize` arithmetic, read arguments and const parameters,
construct and project tuples and named structs, and index arrays with an integer. Generic
arithmetic requires an explicit matching operator bound with an `Output`
binding, as in `pub fun sum[T](x:T, y:T) T where T: Add[T, Output = T] { x + y }`.
The client checks the bounds even if the body never uses the operation.
Templates can call top-level runtime functions in the same module or
in other modules resolved when the library is published.
Publishing includes their dependencies transitively, even when they are
private or absent from the selection. Helpers may be generic or closed
and must obey the same type and expression restrictions. Only selected
functions become public. The index contains the implementation of each helper.
Recursive calls are unsupported.

Templates can use `while` and `loop` with a unit body or a body that
transfers control. A `break` or `continue` targets the innermost loop.
The guard is evaluated before every iteration. A `return` exits the
current function or method.

A `for` loop can iterate directly over a standard integer range such as
`0..n`, `1..=n` or `start..`. The bounds are evaluated once before the
loop. Use one read-only item name or `_` to ignore the item. The inclusive
and open-ended forms stop at the integer maximum without wrapping.
Stored ranges and other iterables remain unsupported in templates.

A template can use `defer` with an expression that produces unit or
transfers control. Names refer to the bindings visible at registration.
The expression reads their values at block exit. For example, in
`defer items[i] = value;` both `i` and `value` are read on exit.
Each iteration runs its registered actions in reverse order, including
on `break` and `continue`. A return or jump from a deferred action
replaces the pending exit. Earlier actions still run when their scopes
are left.

```nia ignore
pub fun first[T,N:usize](xs:[T;N], skip:T, fallback:T) T where T:Sized + Eq[T] {
    let mut i:usize = 0;
    while i < N {
        if xs[i] != skip { return xs[i]; }
        i += 1;
    }
    fallback
}
```

An `if` expression needs a boolean condition. All branches that produce
a value must agree on its type. An omitted `else` supplies unit. Conditions
can use comparisons, `not`, `and` and `or`. A generic comparison needs the corresponding `Eq[Rhs]` or
`Ord[Rhs]` bound. For example, this function reads the array only
when the index is in range.

```nia ignore
pub fun guard[N:usize,T](xs:[T;N], i:usize, fallback:T, enabled:bool) T
where T:Sized + Eq[T] {
    let valid = i < N and xs[i] != fallback;
    if not enabled or not valid { fallback } else { xs[i] }
}
```

A template can expose a public named struct through its signature, body
or dependencies. For example, select `first` to publish this interface.

```nia ignore
pub struct Pair[T, N: usize] { values: [T; N] }
pub fun first[T, N: usize](p: Pair[T, N]) T where T: Sized { p.values[0] }
```

A client importing the index as `data` can construct
`data::Pair[i32, 2] { values: [42, 7] }` and pass it to
`data::first[i32, 2]`. The index includes referenced structs and their
bounds, expands type aliases, and preserves named initializer order.
Use unique public names across modules. Private structs, tuple structs,
`extern` structs and recursive field dependencies are rejected. Client
specialization uses ordinary Nia layout for the selected target. This
does not establish a stable native ABI for these types.

Templates can also construct closed enums, cast them to integers and
match on their variants. For example, select `read` to expose `Pick`
and specialize the function in the client.

```nia ignore
pub enum Pick[T]: i16 { Skip = -7, Use(T) = 300 }
pub fun read[T](x: Pick[T], fallback: T) T {
    match x { .Use(value) => value, _ => fallback, }
}
```

A client can call `data::read[i32](.Use(42), 0)` without the provider
source. Unit, positional and named variants retain their discriminants.
Each arm takes one variant pattern or a final wildcard. Its body can be
an expression, a block, or a direct `break`, `continue` or `return`. Payload fields can bind a local
or use `_`. Nested match
expressions are supported. Open enums, nested payload patterns and
multiple alternatives in an arm are rejected. Regenerate development
indexes that used the previous struct table.

Bounds can refer to public source traits from resolved modules. The library
exposes each referenced trait under its declared name. Names must be unique.
For example, a provider can publish `read` with the following contract.

```nia ignore
pub trait Read { fun get(&self) i32; }
pub fun read[T](x:T) i32 where T: Read { x.get() }
```

A client importing this library as `data` can implement `data::Read` for
its own type and call `data::read`. Traits can have type and `usize`
parameters in any order, along with associated types. Methods can use `self`, `&self`, `&mut self` or no receiver.
Their arguments and results can use scalars, `Self`, trait parameters and
associated types fixed by the calling bound. Supertraits and their associated
type bindings are preserved, including projection keys that bind a supertrait
associated type. Default methods can call required and inherited methods. A
provider or client implementation can override them.
Provider implementations support the same type and `usize` parameters,
structural types and bounds as templates. For example, an extension can
implement a trait for `[T; N]` subject to `where T: Sized`. Method bodies
follow the same expression restrictions as private helpers.
Traits can also declare associated constants. For example, a library can
publish `accept` and let the client implement `data::Measure` for its own
type. The client must supply an array of the resulting length.

```nia ignore
pub trait Measure { const Value: usize; }
extend[T, N: usize] [T; N] : Measure where T: Sized {
    const Value: usize = std::builtin::size[T]() * N;
}
pub fun accept[T](value: [u8; [T as Measure]::Value]) u8
where T: Measure {
    value[0]
}
```

A closed implementation supplies a checked scalar value. A generic
initializer deferred until specialization must have an explicit `usize`
type and use supported length arithmetic, layout queries, constants or
projections available through its bounds. The index carries the value or
the operations needed to compute it. No provider source is required.
Trait methods can declare type and `usize` parameters in any order and use
them in signatures, `where` bounds, defaults and overrides. Source-free
indexes preserve the method contract and the client specializes the call.
For example, `Pick[N: usize, A]` can declare a method `pick[T, M: usize]`
taking arrays of lengths `N` and `M`. The client supplies the trait arguments
in declaration order, as in `where R: Pick[2, i32]`. Call a mutable method on a
`let mut` local, a writable projection or an enclosing `&mut self`.
Republish development indexes containing traits or local bindings with
the current compiler before importing them.

#### Library contract and reuse

For `nia emit --exe --cache-dir <path>` without library imports, a matching
loader manifest and executable cache entry allow the driver to restore the
output without starting a compiler session. If the loader cannot establish
the full set of inputs, the driver can run a check before reuse. Imported
libraries need call and function reference information to determine native
link requirements. This discovery can start a compiler session before lookup.

Pass the same `--cache-dir` to consecutive `nia check` processes to reuse
a matching check report. The generated module has a logical identity based
on the library series. Moving the index or replacing an implementation with
the same exported signatures preserves that input. Changing a signature
invalidates the report. An edited client still requires a new check.
Signature queries retain the complete source of their own module. Other
modules can reuse signatures across runtime function and method body edits,
including edits before a referenced declaration. Const function bodies
remain part of the shared input.

Executable checks can also reuse individual function facts across processes
when the owning module, dependency declarations, resolution graph, provider
demands and compiler environment match. Reusable facts include resolved
calls, function references, generic instances, trait obligations and
implicit conversions and typed symbolic const operations in the owning
source. Function-local diagnostics are replayed with their
original locations. Cross-file diagnostics and unsupported types require
a fresh check. Complete reports still depend on the full sources.

With detailed timings, `frontend.function_facts_reuse_hits` counts restored
functions and `frontend.function_facts_checked` counts functions checked in
cache-enabled reachability passes. Both count work across rounds.
The counters ending in `_with_calls`, `_with_instances`, `_with_traits`
and `_with_demands` describe overlapping subsets of the restored functions.
`compiler.checked_bodies` includes restored functions.

The compiler derives the signature from each selected public function.
It accepts primitive integers, floats, bool, char, unit, fixed vectors,
tuples, fixed arrays with resolved lengths, optionals and non-variadic Nia
function pointers. These types can nest. Callback arguments and results
follow the same restrictions. The compiler checks the complete shape
before binding a call. Each value permits up to 256 type nodes and 32
levels. Tuples, record fields and parameter lists permit up to 64 members.

An exported signature can refer to a public, non-generic struct with named
fields defined in the library entry module. Clients use the imported name,
for example `math::Point { x: 1, y: 2 }`. Each entry binds the library series,
type names and ordered field names and types of all records it uses.
Renaming a field breaks compatibility even when the layout stays the same.
Tuple structs, extern structs and types owned by other modules are excluded.

Use ASCII identifiers starting with a letter. The names `isCompatible` and
`nia_query_*` are reserved for bindings. Plugins also reserve `load`. The compiler checks
each declaration against a visible function. The native boundary excludes
arbitrary pointers and runtime service imports. It uses
an internal batch query protocol and carries no cross-build stability
guarantee. See the [library design](../dev/library-abi.md).

## `nia fmt`

```text
nia fmt <file>
nia fmt --check <file-or-directory>
nia fmt --write <file-or-directory>
```

`nia fmt` formats one source file and prints the result to stdout; the file
itself is not changed. It indents each line by four spaces per level of
nesting, writes one space on each side of an infix operator, `=`, and `=>`
within a line, and removes trailing whitespace. Line breaks, comments, and
literals stay as written: the formatter neither wraps nor joins lines. A
continuation line, such as the next line of a broken condition or method
chain, is indented one level deeper. Delimiters opened on the same line
share an indentation level.

`--check` prints the paths that need formatting and exits with status 1 if
there are any. `--write` updates changed files in place. Both options accept
a directory and recursively select its regular `.nia` files, skipping
symbolic links and junctions.

On a syntax error, `nia fmt` reports the diagnostic and exits with status 1
before printing formatted source or writing any file.

## `nia build`

```text
nia build [step] [options] [-- <program-args>...]
```

`nia build` runs the named step, or the package's default step, after every
step it depends on. Steps come from the manifest and from `build.nia`;
`nia build --list` prints them. A `[library]` becomes the step `library`,
which checks every function of the library as `nia check` does, since no
artifact compiles a library on its own; the default step includes it.
Executables and the library step are collected into the aggregate step `main`,
which is the default; test suites are collected into `test`; `all` is the
union of both. `nia build test` runs every test suite; `nia build all`
builds and runs everything.
Outputs go to `build/out/`, as described in
[The Build Directory](#the-build-directory). When a run step's program exits
with a nonzero status, `nia build` reports the step as failed and exits with
status 1.

Arguments after `--` are passed to the program of the selected run step,
after the arguments its build script configures:

```sh
nia build run-greet -- --verbose "two words"
```

The step must be named before `--` and must be a run step:
`nia build -- run-greet` names no step, and `nia build unit -- x` names a test
suite; both are errors.
The arguments are not part of the configuration. `build.nia` does not see
them, and changing them reuses the configured plan and the compiled program.

A step name consists of ASCII letters, digits, `-`, `_`, and `.`. A public
step name, one that `nia build` can select, also must not start with `-` or
be `.` or `..`, so that it cannot be read as an option or a path. It must not
start with `nia-internal-test-compile.` either, the prefix of the steps that
compile test suites. Manifest artifact names follow the same rule, because
each one names a step.

| Option | Effect |
| --- | --- |
| `--root <dir>` | starts package discovery at `<dir>` |
| `-p, --package <name>` | selects a workspace member; repeatable |
| `--workspace` | selects every workspace member; not allowed together with `-p` |
| `--locked` | fails instead of changing `nia.lock` |
| `--offline` | uses cached Git checkouts, registry indexes, and registry archives only |
| `-k, --keep-going` | after a failure, keeps running the actions that do not depend on it |
| `-j, --jobs <count>` | limits concurrent actions |
| `--lto <off\|thin\|full>` | selects link-time optimization for the build runner, which is built at `-O0`; artifacts use `withLto` |
| `--cpu <level>` | selects the [CPU level](platform-support.md#cpu-levels) of artifacts built for the artifact target, over the manifest's `[profile.*] cpu`; artifacts pinned with `withCpu` keep their level |
| `-q`, `-v` … `-vvv`, `--progress <mode>` | progress output; see [Progress Output](#progress-output) |

These options inspect the build instead of, or in addition to, running it:

| Option | Effect |
| --- | --- |
| `--list` | prints every step and its kind without running any |
| `--dry-run` | configures and validates the graph, and predicts each action's cache decision (`hit`, `miss`, or `unavailable` when the action's inputs do not exist yet) without running build actions |
| `--explain` | shows the selected step, targets, configuration, dependencies and whether each was loaded and used, observations, tools, the action closure, and every cache decision with its invalidated components |
| `--print-plan` | prints the frozen graph and selection context, including module imports, artifact outputs, action outputs, and step dependencies |
| `--print-cache` | prints configure and action cache hits and misses; with `--dry-run`, reports predicted outcomes without restoring outputs or publishing records |
| `--print-observations` | prints the facts recorded by configuration probes |

Text cache records show the outcome and reason, publication status, declared
outputs, and any invalidated identity components. With
`--diagnostics-format=json`, these products are JSON records with the same
information.

## The Build Directory

Everything Nia writes lives in one `build/` directory beside the root
`nia.toml`, the workspace root in a workspace:

| Path | Contents |
| --- | --- |
| `build/out/` | build outputs; `build/out/<member path>/` for a workspace member |
| `build/cache/` | reusable results: compiled build scripts, configurations, compiler products, command results |
| `build/tmp/` | files of builds in progress |
| `build/packages/` | fetched Git checkouts and registry packages |
| `build/registry/` | downloaded registry indexes and archives |
| `build/packages.lock` | a lock that keeps concurrent `nia` commands from changing fetched packages at the same time; not the dependency lockfile `nia.lock` |

`nia clean` removes the first three and keeps the rest.

## Progress Output

`nia build` reports progress on stderr. The products you ask for
(`--print-plan`, `--print-cache`, `--print-observations`, `--explain`,
`--list`) go to stdout, as does the standard output of external
commands and test suites in text modes. A failed command's report names its
exit status; it repeats the command's last output only with
`--diagnostics-format=json`, where that output was captured instead of shown.

Each action the selected steps need is counted once, and ends with one outcome:

| Outcome | Meaning |
| --- | --- |
| cached | the result was reused from `build/cache/` |
| executed | the action ran |
| no-work | the step has nothing of its own to do, such as an aggregate |
| failed | the action failed |
| cancelled | the action did not run because another one failed |

The build finishes with a summary such as
`Finished 3 actions in 982ms (1 cached, 1 executed, 1 no-work)`, with failed
and cancelled counts added when there are any. A `--dry-run` or
`--list` ends with `Configured build in ... (N selected actions)`.

A run step, or any external command that declares no outputs, gets the
terminal instead: the summary of what finished so far comes before it,
followed by `Running root:run`, and nothing is printed after the program
unless the build fails. `nia build run` therefore ends with the program's own
output, as `cargo run` does. From `-v`, progress keeps reporting every action
and closes with the full summary.

Repeat `-v` (`--verbose`) for more detail. Each level includes the one before
it:

| Level | Text output |
| --- | --- |
| `-q`, `--quiet` | no progress; diagnostics and requested products remain |
| default | the summary, or the summary and `Running` line before a run step |
| `-v` | whether the build runner and plan were reused, then one line per action in plan order, such as `[1/3] Cached root:app (compiler-emit, 699ms)`; a no-work action is shown as `Complete` |
| `-vv` | waves of ready actions, each action's start with its queue and resource-permit wait, waits for dependencies, locks, and resource permits, and resource-permit usage |
| `-vvv` | the cache decision on each completion line, such as `; cache miss: not found`, and the compiler's checking, code generation, and linking activities |

`-q` cannot be combined with `-v`, and the level stops at `-vvv`.

`--progress <mode>` (or `--progress=<mode>`) selects the output form:

| Mode | Output |
| --- | --- |
| `auto` (default) | a live status that redraws in place, when stderr is a terminal, `TERM` is not `dumb`, and `CI` is unset; plain text otherwise. With `--diagnostics-format=json`, no progress |
| `plain` | append-only text lines |
| `json` | JSON Lines, described below |
| `none` | no progress |

The live status is one line, `Building [completed/total actions, n active]`
followed by the first active action and the elapsed time. From `-vv` it becomes
a panel of up to eight rows: the wave and counts, resource-permit usage with
the number of active, queued, and dependency-blocked actions, then the pending
actions in plan order with their waits. It first appears after 250ms and
redraws at most every 100ms, so short builds print only the summary.

### JSON Progress

`--progress=json` makes stderr entirely machine-readable: diagnostics default
to JSON, and timings to JSON when `--timings` is on. Combining it with an
explicit text format, or with `-q`, is an error, as is `--progress=plain` with
`--diagnostics-format=json`. External command output is captured rather than
forwarded.

Every line is one object with `"kind": "build-progress"`, `"schema_version": 1`,
`event`, `sequence`, and `elapsed_ms`. `sequence` increases but may skip
numbers. Actions are written as `{"package": ..., "name": ...}`, and an action's
`ordinal` is its 1-based position in plan order.

| Event | Level | Fields |
| --- | --- | --- |
| `build-started` | default | none |
| `build-finished`, `build-failed` | default | `completed`, `total` (omitted when the build failed before selecting actions) |
| `phase-started`, `phase-finished` | default | `phase`: `resolve`, `prepare`, `runner`, `configure`, `preview`, or `execute`; finish adds `duration_ms`, `success` |
| `selection-ready` | default | `total`, `actions` in plan order |
| `action-finished` | default | `action`, `ordinal`, `action_kind`, `outcome`, `cache` (for cacheable actions), `duration_ms`, `completed`, `total` |
| `phase-cache-decision` | `-v` | `phase`, `reused` |
| `action-started` | `-v` | `action`, `resource_class`, `wave`, `scheduler_wait_ms`, `resource_wait_ms` |
| `action-cache-decision` | `-v` | `action`, `cache` |
| `wave-started` | `-vv` | `wave` (0-based), `actions` |
| `action-queued` | `-vv` | `action`, `resource_class`, `wave` |
| `action-wait-started`, `action-wait-finished` | `-vv` | `action`, `wait`; finish adds `outcome` and `duration_ms` |
| `phase-wait-started`, `phase-wait-finished` | `-vv` | `phase`, `wait`; finish adds `outcome` and `duration_ms` |
| `resource-usage-changed` | `-vv` | `capacity`, `used`, `generation` |
| `action-described` | `-vvv` | `action`, `action_kind`, `inputs`, `outputs`, `total_inputs`, `total_outputs` |
| `action-activity-started`, `action-activity-finished` | `-vvv` | `action`, `activity`: `checking`, `codegen`, `linking`, or `compiling and linking`; finish adds `duration_ms`, `success` |

`outcome` on `action-finished` is `cached`, `executed`, `nowork`, `failed`, or
`cancelled`. `cache` is `{"status": "hit"}`, `{"status": "miss", "reason":
...}` with `reason` `not_found`, `invalidated`, `uncacheable`, `corrupt`,
`read_error`, or `write_error`, or `{"status": "unavailable", "reason":
"identity_unavailable"}`. `wait` is `dependency`, `resource permit`,
`output lock`, or `cache lock`, and a wait's `outcome` is `acquired`,
`cancelled`, or `failed`. `resource_class` is `cpu`, `io`, or `conservative`.
Paths in `inputs` and `outputs` are `{"root": {"kind": ...}, "path": ...}`,
relative to a package, the build or cache directory, the toolchain, or an
artifact. Progress never includes process arguments, environment values, or
generated file contents. Later releases may add fields within schema
version 1.
