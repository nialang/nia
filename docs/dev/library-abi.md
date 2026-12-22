# Nia library contracts

This is a design for independently compiled packages and replaceable native
libraries. The [current stability guarantee](../reference/abi.md#stability)
still covers only C. The [executable examples](../../crates/nia-abi-check/tests/library_contract.rs)
exercise the internal classifier and a model of compatibility on decoded
records. They do not load a binary package.

The implementation is an experimental library pipeline. It can publish
closed Nia exports, source-free templates, static/shared artifacts and an
explicit plugin query binding. Library indexes are target- and epoch-bound
and currently require the exact producing compiler executable. Library
records and standalone emit actions share one BLAKE3 digest of the running
compiler per process. Each new process computes its own digest. External
indexes and native files are checked again when read. A client can
record the closed export roots it actually consumed and a replacement can
check those roots without considering unrelated new exports. The recorded
contract currently compares identity, target, activation policy, structural closed signatures and
the producer's parameter-level escape summary and target physical layout
evidence. Layout records include size, alignment, and recursively named field
offsets, and enum records can additionally carry tag layout, payload offset,
variant tags, and per-variant payload fields. The compiler obtains these facts from `nia-layout`, including Nia's
existing physical field reordering, and the query contract carries their
canonical encoding. Requirements reject any size, alignment, field-offset, or
padding placement change for a consumed value.

Each native parameter and result is a table with two required fields.
`parts` is a bounded prefix sequence describing exactly one type.
`layout` records physical evidence as a nonempty preorder sequence. Each
row gives size and alignment. A product also lists field names and offsets
in physical order, followed by one subtree per field. An enum row lists
variant names, discriminants and field descriptors, plus a payload offset
when needed. The tag subtree follows the enum row. Each variant then
contributes its payload layout followed by its field subtrees. Missing,
extra or over-deep rows invalidate the record.

Both index and requirements payloads use one TOML `record` field with an
inline table under the same 256 KiB limit. The encoder writes unsigned
64-bit words directly, including both halves of a 128-bit discriminant.
Readers must preserve their full range. Flattening the layout keeps the
TOML nesting depth independent of the 32-level type limit. This encoding does not change canonical layout
identity in the native query. Regenerate development indexes and client
requirements together.

When opening an index or reading a client requirement, including one
embedded in a dependency, the reader recomputes the expected layout from
the type and the recorded target. It uses the same `nia-abi-layout` rules
as the compiler for scalar and pointer widths, vector storage, products,
arrays and tagged unions. Named Nia records use descending alignment and
size, with ties in declaration order. Enum payload fields use declaration
order. A callback occupies one pointer, and its parameter and result types
must have representable storage. These checks apply even if the checksum
matches and all field ranges fit inside the recorded size.

An inconsistent value invalidates its containing provider or requirements
record. The replacement check compares the original evidence of two
independently validated contracts. A reader never repairs missing or
inconsistent evidence using the replacement. This remains a development
format with no cross-compiler stability guarantee.

Tuple fields stay in declaration order. The layout engine aligns the start
of each field, advances by its storage size, then rounds the total size up
to the largest alignment. Publication uses that same placement rule and
checks the resulting size and alignment against the semantic layout.
For example, `(u8, u128, (), (u8, u32))` has offsets 0, 16, 32 and 32.
The inner tuple has offsets 0 and 4. The full value occupies 48 bytes at
alignment 16. The unit field needs no storage. A unit argument still
evaluates in source order when its call slot is omitted.

Closed native exports currently admit public, local, non-generic enums with a
closed variant set and evaluated discriminants. Unit, tuple, and named payloads
retain their complete declarations. Explicit and implicit tags are serialized
as signed magnitudes and checked against the enum backing type and artifact
pointer width. The source-free binding emits the enum declaration, while
metadata validation cross-checks variant names, tags, payload fields, and
physical layout records before use. Enums nested through pointers, arrays,
optionals, error unions, or callback signatures remain outside the closed
export boundary because their nested physical-layout paths are not yet encoded.
Nested thin function pointers retain their Nia or C calling convention, and
error unions retain both their error and success types. The closed type record
also retains pointer mutability, volatile access, opaque pointees and their
nested value types. C callback signatures are admitted only when their
parameter and result types satisfy the current target's supported C scalar,
pointer or unit rules. Effect records distinguish values returned on success,
values returned on error, values that may be retained, and parameter addresses
captured by returned or retained closure state. The producer derives these
records from checked bodies and interprocedural summaries. Replacement checks
accept only subsets of the recorded effects. These bounded, path-insensitive
summaries do not define general pointer lifetimes, ownership, physical layout
refinements or a cross-compiler requirement format. Compatibility checking
preserves call direction while walking nested callbacks. Callback parameter
and result positions are reversed relative to the provider call, and the
current refinement rule only allows the corresponding opaque pointer
mutability weakening. Volatile pointers and all other shape changes remain
exact. This work therefore does not establish a stable, cross-compiler Nia
ABI.

Effect provenance follows explicit pointer/integer casts in either direction
and integer operations such as addition. Pointer-derived address bits therefore
remain visible when returned or stored through an interprocedural integer
helper. An unknown call conservatively records integer arguments as retained,
since its implementation may preserve those bits for later address use.
Ordinary integer identity returns and comparisons do not acquire pointer
effects. This tracks address-derived values and does not define the lifetime or
validity of an arbitrary integer later interpreted as an address.
Copying an ordinary scalar into returned or retained closure state does not by
itself count as capturing an address.

The escape solver tracks the current address representation independently
of its source. Casting or feeding an integer through an opaque callback on
a loop edge cannot grow a history of casts. Output fields and closure slots
share a bounded access path. Exceeding its depth forgets position while
preserving the source, capture and address effects. Direct transfers and
recursive summary substitution use the same rules. The wire representation
remains six parameter sets, split by channel and capture.

Closed native exports currently reject `@[trackCaller]` definitions. Their
implicit source-location parameter is part of the internal Nia call record, but
the native query and generated binding do not yet carry a tracked-caller
contract. Publication fails before an index or native artifact is produced.
This is an explicit boundary, rather than an assumption that the hidden
parameter can be omitted.

Closed native exports also reject trait-object parameters and results. The
internal representation has a data pointer and vtable, while a replaceable
library contract would need a frozen table identity, method order, associated
type bindings, upcasts, receiver rules, and tracked locations. Those records
are not carried by the native query today, so publication fails before an
index or artifact is written. The compiler identifies direct and nested
trait-object parameters/results with a publication diagnostic that names the
missing stable native table contract. Source-free trait templates remain
available when the client can choose the implementation at specialization
time.

### Runtime-shared generic bodies are not a published ABI

Nia does not currently promise that an already-built client will dispatch a
generic function body to a replacement library at runtime. Generic templates
are delivered as checked semantic input and specialized in the client, where
the client's types, const values, layout facts, and trait witnesses are
available. A native export selected for a static or plugin binding must be a
closed, non-generic definition. Publication rejects an open export before
writing an index, and the source-free template path remains available for
client-side specialization. A library that needs runtime replacement of a
generic algorithm must publish a closed entry with an explicit descriptor
contract or enumerate the supported closed instances.

## Client requirements (implemented experimental scope)

`nia-package-metadata::library::Library::requirements` records a sorted list
of selected export declarations together with the publisher, library name,
compatibility series, protocol epoch, target and execution requirements.
The record is suitable for
persisting beside a client build. `check_requirements` checks only those
roots. It accepts an added unrelated export, and rejects an identity change,
missing root or changed closed signature before native slots are selected.
Each export record contains sorted, unique source-parameter indices for values
returned on success, returned on error, retained by the provider, and captured
by returned or retained closure state. Malformed, duplicate or out-of-range
indices are rejected before comparison. A replacement may remove a recorded
may-effect, while adding one fails the root's contract check. The escape
analysis is conservative for unknown calls and reports effects at whole
parameter granularity. Its current records do not encode general pointer
lifetime or ownership guarantees or aliasing. Layout evidence is exact for
the recorded target representation, while general layout refinement rules
remain explicit follow-up work and must not be inferred from signature
spelling. Enum publication is limited to the closed local forms described
above. Layout evidence is target-bound and does not create a cross-compiler
guarantee. Pointer-derived integer values remain tainted through scalar
operations and direct-call summaries. Callback direction currently covers
only the documented opaque-pointer mutability refinement.
The record has a dedicated `NIALIBRQ` payload format with a protocol-owned
magic, bounded TOML payload and digest. Decoding validates the identity, root
ordering, closed value shapes, target and execution contract before use.
Indexes and client requirements share a bounded record reader. Each regular
file contains an eight-byte format magic, a 32-byte BLAKE3 digest and up to
256 KiB of TOML. The reader consumes at most one extra byte to detect an
oversized record. Parse diagnostics identify the document and report a
zero-based byte offset when available, relative to the UTF-8 payload and
excluding the header. The reader omits the input line and includes the
nested TOML key path when available. Parsing and record validation limit
the reason to one line of at most 512 UTF-8 bytes before callers add
paths or dependency context. The same parsing rules apply to publication
declarations, which have no header.

Only a missing sidecar allows first use. An unreadable,
dangling, malformed or oversized sidecar stops emission before link or
executable cache restoration.
`ClientRequirements::write` publishes a complete sidecar and
`ClientRequirements::read` validates it again. `Import::open_for_requirements_file`
loads that sidecar and rejects a replacement before linking or loading its
native artifact. Executable emission now collects called and referenced public
functions from checked semantic facts and resolves them against the opened
library interface. A linked `isCompatible()` queries every native export, so
the client sidecar and any published dependency edge record the full table.
For a plugin, `load()` requests the whole table and records all its exports
in the executable's requirements. The plugin's `isCompatible()` only reads
the binding's loaded state and adds no requirements. Client-instantiated
templates have no runtime ABI root of their own, while their calls to native
wrappers remain visible in the semantic root set. The CLI stores each
non-empty requirement beside the executable in a hashed, alias-specific
`.requirements` directory. It checks existing requirements before selecting
native link inputs and updates or retires the sidecar only after executable
emission succeeds, including a verified executable-cache hit. A failed
replacement leaves the previous executable requirements intact.

The CLI regression `independent_projects_exchange_persisted_requirements_across_library_releases`
publishes v1 and v2 from separate provider directories, removes provider source
files, and builds the client in a third directory. It verifies that the v2 image
serves an unrecompiled v1 executable, that the saved v1 roots accept an added
unrelated export, and that a v2 client's persisted roots reject a v1 provider
even after the client source is edited to remove its calls. This is evidence for
the same-build path on Windows x64 and Linux x86-64.

### Comparing client requirements across compiler builds

An index identifies its producing compiler image. An existing executable's
requirements describe its consumed contracts independently of that image.
The experimental [two-build test](../../crates/nia-cli/tests/native_library/history.rs)
uses distinct compiler binaries with the same schema, protocol epoch, host
target and toolchain resources. Each publishes its own static library and
removes the provider source. A client can be rebuilt with the other
compiler and that compiler's own index when the consumed callback contract
narrows its retention effects. The other export can change in the opposite
direction. Restoring a provider that retains more than the updated client
allowed must fail and preserve both the executable and its requirements.

The ordinary workspace regression runs the retention change with one
compiler and a shared executable cache. It restores the first executable
and its deleted sidecar, then checks that the replacement misses that
cache entry. Restoring the replacement must reproduce its bytes and
updated requirements. Repeating the first invocation must now fail
before its previously verified warm entry can overwrite either file.
The two-build test runs the same sequence in both directions.

To run the test, set `NIA_TEST_PREVIOUS_COMPILER` to the absolute path of
a trusted previous host compiler using this checkout's `lib`. Run the
following command with the [usual host flags](testing.md#gates) before
the standalone `--`.

```sh
cargo test -p nia-cli --test cli -- --ignored --exact native_library::history::same_schema_compilers_exchange_historical_requirements
```

Run the independent cache test with the same two compilers and flags.

```sh
cargo test -p nia-cli --test cli -- --ignored --exact native_library::history::distinct_compilers_do_not_share_semantic_or_native_products
```

It checks same-image warm hits and different-image misses in a shared
directory. It changes output paths to exercise the object and link caches
below the standalone action. It also compares a rejected method bound
with a clean check, even if the older compiler accepted the call.

Both directions still reject a foreign native index. This checks re-linking
against persisted requirements within one development schema. It does not
authorize loading a replacement built by another compiler into a running
client, reading obsolete schemas or assuming ABI stability across releases.

## Units of publication

A package supplies declarations, instantiation inputs and native definitions.
A replaceable entry makes a narrower promise to an already built client.
Ordinary `pub` continues to control source visibility. The publisher selects
roots, delivery policy and public names in the package build description.
Resolution must find a unique declaration and check every reachable obligation
before publication. The standard library follows the same rules as a dependency.
Keep a source build available for comparison.

Consider a package with a function `adjust`, a fixed record `Header`, an
opaque writer, a callback API `visit` and a generic `read[T]` that uses
`Source.Item`. A client using `adjust` can pick up a compatible fix on next
start with a dynamic binding. A static executable needs relinking. An inlined
copy needs regeneration. A second client with a new implementation of
`Source` can reuse the declarations and template even when the provider has
never seen that concrete type.

| Identity | Contents | Used for |
| --- | --- | --- |
| Source | resolved origin, namespace, package, full version, lock digest, logical module, generated inputs and mappings | source queries and diagnostics |
| Library | publisher and origin binding, library name, chosen compatibility series, protocol epoch | coexistence and replacement |
| Entry | library identity, stable export name, kind, nominal owner and canonical arguments | locating the promised declaration |
| Contract | target ABI, normalized type and effect closure, physical records and runtime obligations | checking a candidate under the same entry key |
| Build | exact compiler and resources, dependencies read, target, options and backend inputs | reusing work |

Patch version, local paths and session IDs do not enter the library key.
A re-export keeps its original owner. A renamed file can keep the public name.
Compare complete keys after indexing by digest. Report conflicting shapes under
the same key with both dependency paths. One implementation must satisfy all
requirements in a load domain for one series. Distinct series have different
nominal identities, install names and entry points. Independent private static
copies cannot share state implicitly. State with process identity requires one
designated owner. Check native C names for conflicts independently.

## Artifact contents

Keep compiled distribution separate from the registry source archive.
The index binds each section to the source, role, target constraints, required
capabilities, offset, length, content digest and dependencies. Use fixed-width
little-endian numbers, length-prefixed strings and canonical map order. Preserve
semantic list order. Resolve stable keys to local indices only after validating
uniqueness. Enforce size and reference limits, checked arithmetic, disjoint
ranges, valid tags and closure of required references before use. Allow nominal
recursion through indirection and reject infinite by-value layout.

* The source interface carries normalized declarations, conditional selection,
  visibility and re-export routes, candidate indices, associated bindings,
  layout and constant facts, escape summaries and diagnostic origins. Map the
  stable type graph into the consumer's arenas. Checking requires no native
  payload.
* Templates carry checked bodies with stable references and relocations,
  constraints, adaptations, closures, static initializers, const evaluation
  inputs and any unresolved obligations. Preserve definition scope. Supply
  private dependencies transitively via templates, native members or promised
  support entries. A support entry referenced by shipped client code inherits
  its compatibility lifetime. Machine code alone cannot answer a new const call.
* Native sections index definitions, unresolved references, runtime services,
  target variants, instance groups, import and export contracts and object or
  image digests. A bare archive cannot reconstruct the source interface.

Verify integrity against the selected release and locked source. Replacements
verify their own release integrity and the old client's requirements. Require
the same protocol epoch and supported capabilities. Private IR requires an
exact compiler build until its encoding and semantics have independent
producer and consumer tests. Incompatible protocol changes require a rebuild
or an explicit C bridge. Missing optional acceleration data may fall back to
source. An explicit binary dependency with missing requirements fails at the
first unsatisfied path, for example `app -> read[Sensor] -> Source.Item`,
including expected and supplied records, target and origin.

### Bundled native-library dependencies

The `.nialib` manifest records each directly mapped library dependency by its
source-module alias, complete library identity and package-relative child
index path. When a publishing compilation calls a dependency's native export,
the edge also stores the exact `ClientRequirements` roots used by that
compilation. Publishing copies the selected index and verified native files
into the package tree. Child indexes are resolved relative to their containing
package, so relocation does not preserve build-machine absolute paths.

An imported interface template can make a native call in the new provider's
own object. When republishing, the provider records that native dependency
and its consumed exports directly, even when only the interface was mapped.
The archive consumer can then resolve the call without linking an interface
or guessing which templates the provider instantiated.

Import resolution opens each child index relative to its containing package.
Even byte-identical parent indexes can point to different files after
relocation. Every route must satisfy the recorded identity and requirements.
Missing child indexes, alias collisions, cycles and conflicting distributions
fail before bindings are installed. A direct mapping cannot hide a broken
bundled copy. Diagnostics include the route to the failing dependency.

Each library identity has a single compiler binding and at most one native
link input per image. A direct mapping takes precedence for that input.
The compiler preserves each alias for checking and saving client requirements
and orders the bindings with dependents before dependencies for archive
linkers. Interface checks need only the indexes. Before linking, every
physical copy of a required native artifact must match its digest.

An index can name up to 256 direct dependencies. Resolution allows up to
32 edges on a path and 65,536 edge visits across the mapped roots. Each
route counts, even when it reaches an existing binding. Before copying any
files the publisher applies the same limits to the new package, including
the new top-level edges and any roots promoted by template instantiation.
It rechecks the exact mapped index against the digest from resolution,
then writes that index under the canonical name in the bundled package.

The CLI E2E `static_library_publication_carries_source_free_library_dependencies`
publishes `A -> {B, C} -> D`, removes all provider source from the consumer
path, links and runs with only A mapped, and checks that incompatible
requirements, missing child artifacts and different same-identity D
distributions fail before use. Windows x64 and Linux x86-64 runs pass.

For each executable or shared image the linker starts with the native calls
and references in that compilation. An archive contributes its required
children to the same link. A shared image owns its own outgoing references.
The consumer still verifies the required transitive artifacts even when its
linker only needs the immediate image. The publisher links the verified
staged copies matching the resolved index fingerprints. A mapping alone
does not add an image dependency. COFF links the import library, ELF uses
the SONAME and `$ORIGIN`, and Mach-O uses the `@rpath` install name and
`@loader_path` on each image that needs a shared dependency.

The Windows x64 and Linux x86-64 CLI tests move a source-free package,
reject missing and altered child images, and run the relocated executable
with only its images installed beside it. Both a direct call and a call
through a static archive exercise this layout. PE and ELF inspection checks
which image imports the leaf. Cross-link tests inspect the two Darwin
architectures. Native Darwin execution, authenticated distribution and
cross-compiler compatibility require separate evidence.

Template bodies can call a dependency's closed native export through a
serialized library-call operation that records the dependency identity,
export name, and complete argument and result types. The generated source-free
binding imports the compiler-owned module for that identity. Publication and
index loading both require a matching bundled dependency and a recorded
requirement for the referenced export. The CLI regression publishes a wrapper
template around a native export, removes the provider source, maps only the
wrapper index, and builds and runs the resulting client. This currently covers
closed, non-generic native functions on the tested Windows x64 and Linux x86-64
paths. The full cross-target ABI and object-ownership matrix remains open.

## Boundary admission

Freeze every observable type reachable from a public root. Expand aliases.
Keep nominal identities distinct even for equal representations. Record source
field identity, physical offset, size, alignment, valid values, array length
and stride, discriminants, payload offsets and active union member rules.
Padding remains unobservable. Native field reordering is reflected in offsets.
Changing tags or adding cases to a closed enum breaks exhaustive consumers.
Use a fixed integer with defined unknown-code behavior for extensible status.

An opaque handle declares nullability, owner, permissions, lifetime, creation
and destruction operations. Consumers cannot allocate its private storage,
inspect offsets or release it through a different heap. An ordinary dereferenceable
pointer still requires the pointee contract. Specify aliasing, retention,
volatile access, alignment and bounds obligations. Mutable access alone gives
no uniqueness guarantee. A slice carries the address and element count,
including zero-sized elements.

Use `nia-layout` and `nia-abi-check` as the compiler classifiers. For each closed
call preserve source types separately from passing modes. Replace interned
IDs with canonical type keys. Include target, convention, extension and
register rules, variadic status, hidden positions and backend attributes.
Reject publication if a target mapping cannot be reproduced. Keep explicit
C calls under the target C classifier.

* A caller provides a fresh aligned copy for each indirect argument and
  distinct storage for an indirect result. The destination precedes receiver
  or state and ordinary arguments. A tracked location follows them and its
  file data must outlive use. Omitted zero-sized slots still evaluate in
  order. A diverging result has no normal exit.
* Use baseline vector register width, including widened mask lanes. The
  limit is 16 bytes on x86-64 and AArch64, zero on x86. Deployment checks
  additional CPU features separately.
* Optional and error unions use a byte tag and aligned payload. Null and
  success use zero, present and error use one. Read only the active channel.
  Error conversion belongs to propagation, with the original location.
  Deferred cleanup can change the exit. Traps do not unwind and exceptions
  cannot cross. Report recoverable cleanup failures explicitly.
* Bind associated types before exposing a trait object. Freeze the data and
  table representation, receiver, method order including defaults, parent
  segments, upcasts, signatures and tracked locations. Even appending a slot
  can overrun an older client table. Publish a separately negotiable interface.
* Thin callbacks retain their convention and tracking. Callable views borrow
  state and entry for synchronous use by default. Specify reentrancy, thread,
  concurrency and retention bounds. Durable registrations need an owner,
  cancellation and release. Stop admission and drain in-flight calls before
  release.
* Declare upper bounds for returned and retained parameters, including
  addresses captured on either path. Check defaults and specializations too.
  The public summary and internal propagation facts both keep success and
  error returns separate. Only the internal facts preserve access paths
  for replay. Neither product proves arbitrary pointer lifetimes.
* Transfer a complete allocator block or use the producer's destroy operation.
  An aligned interior address can differ from the allocation base. Define
  ownership on every exit, retries and explicit retain/release. Copying a
  handle grants no second release right. Publish data via owner accessors to
  avoid copy relocations. Constant addresses carry no type identity.

## Generic supply

The current index stores a restricted expression language extracted from
checked body IR. Generic binders and parameter references use declaration
positions. Flat postfix type and expression records have bounded lengths,
arity and nesting. The reader checks binder kinds, stack operands, projection
indices and the final result type. The generated module reconstructs the
validated expression using compiler-owned names. The consumer checks this
module and specializes it through ordinary compilation. No producer source,
session-local type ID or process address is required.

Each parameter, result, predicate subject, trait argument, associated type
binding and body uses the same
postfix language. A stack entry holds a type, a symbolic `usize` or a
runtime value. An array consumes an element type and a symbolic length.
A layout operation consumes a type and produces a symbolic `usize` using
the stable size or alignment tag. Arithmetic preserves operand order and
becomes a runtime value if either input is a runtime value. Only symbolic
lengths can enter types. The reader compares structural types, including
length expressions, before rendering the binding. The ordinary consumer
checks bounds and evaluates open layouts after substitution.

Predicates group bounds on one subject. Each bound carries the stable
identity of a builtin trait or an interface-local trait slot, ordered type
arguments and named associated type equalities. The reader checks arity
and names against the corresponding
descriptor before generating a clause. For arithmetic on generic operands
the operator, left type and right type must select one explicit bound
with an `Output` binding. The consumer resolves implementations for the
actual arguments during specialization.

An associated type projection in a generic parameter or result carries its
trait slot, associated member index, subject and ordered trait arguments.
Validation requires one matching predicate on that subject and checks the
member against the trait declaration. A supplied equality is substituted
immediately. Supertrait expansion can supply the matching predicate and its
equality. Without one, the generated Nia signature retains the projection so
the client's normal solver resolves it from the selected implementation.
Trait default method signatures use the same bound lookup and retain an
unresolved projection when the generic context does not state an equality.

The producer interns public source traits by defining module and definition.
Each distinct trait supplies one public declaration in the generated module.
Conflicting public names fail publication. A dispatch record selects the
trait and method by slot. The operand sequence is the subject, trait
arguments in declaration order, method type arguments, method constants,
optional receiver and ordinary value arguments. The record carries separate type, constant and
value counts. The reader checks them against the declaration and restores
the interleaving of type and constant arguments before emitting a call.
The reader requires a unique matching bound and substitutes its
subject, arguments and associated equalities into the method signature.
Clients can implement these declarations for their own types.

The producer collects resolved implementations through the compiler's trait
candidate query. Each extension has its own type and constant binders,
predicates, target, trait arguments and associated types. Functions and
extensions share the same type and predicate encoding. A method body belongs
to a declaration or an extension and refers to its method by declaration
index. A missing override inherits the default. The reader checks for
duplicate bodies, missing requirements and type mismatches in that scope.
The client's normal solver selects the implementation.

Supertrait edges use the same trait slots and bound records, including type
and `usize` arguments and associated-type equalities. The reader preserves the declared
supertrait list and expands inherited bounds when validating method calls.
Trait registration follows definition identity and shared ancestors occupy one
slot. Trait-level predicates and their referenced declarations are preserved
as part of each trait contract. Signature collection lowers bound projection
keys to their validated implied trait bounds. The index stores those as ordinary bounds, so
the reader checks their arguments and associated equalities using the same
path as directly written bounds.

### Current template boundary

Source traits can declare associated types and constants, runtime methods,
defaults and supertraits. A constant declaration uses a scalar, Self, a
trait type parameter or an associated type. Each implementation supplies exactly one value per
constant, in declaration order. A closed value comes from the checked const
result, including when a private definition contributed to that result.
The record stores an integer sign and two magnitude words, a Unicode scalar,
a boolean or finite floating-point bits. A `usize` uses the ordinary length
record. Publication and import check the target width, including for `isize`.

A deferred initializer requires an explicit `usize` type. Its operations
are literals, constant parameters, layout queries, bound projections and
`+`, `-`, `*`, `/` or `%`. The reader checks the implementation's predicates
before adding the witness being defined. It rejects runtime calls and
argument reads in this context. A projection identifies a trait slot and
member, its subject and its arguments. The reader resolves the member type
under exactly one bound. A projected `usize` can enter an array length or a
value expression. Other scalar projections produce values. Specialization
selects the witness and evaluates open lengths in the client.

Trait declarations and their methods can each mix type and `usize`
parameters in any order. The trait record carries the ordered binder kinds.
Every bound, implementation, projection and dispatch supplies one argument
per trait binder in that order. The reader checks the kind of each operand
and matches the complete witness, including constant values. For example,
`Offset[2, i32]` and `Offset[3, i32]` select distinct associated constants.
Inherited bounds substitute both kinds before matching the parent witness.
A runtime integer cannot occupy a constant slot.

The `const_witness_client_edits_preserve_results_and_missing_instance_diagnostics`
test changes one of two client implementations that differ only by a
constant. It checks executable reuse before editing and compares the edited
result with a fresh build. Requesting a third instance must identify
`Select[4, i32]` at the same call site with both caches.

A method signature uses the same postfix type operations as a function,
including arrays and projections.
Trait parameters come first in a signature or default body. An override
body starts with the implementation parameters instead. Both scopes append
the method's own parameters. The combined limit is 64. The reader maps
the declaration's method slots into the body scope even when the trait and
implementation have different arities. The method binder list and dispatch
counts are mandatory. Regenerate older development indexes containing
trait declarations or local bindings. The method receiver mode distinguishes
no receiver, a value, a read-only borrow and a mutable borrow. Dispatch to
`&mut self` requires a writable place or a reborrow of the enclosing mutable
receiver. A borrowed receiver can supply a field access or a compatible
receiver. It cannot be consumed as a `Self` value or reassigned. A mutable
borrow can call a read-only method. Runtime-shared generic bodies remain
unsupported.

Trait methods may declare `where` predicates. The index stores
them relative to the trait declaration and carries the same contract for
default bodies and implementation overrides. Import validates that each
body retains the declared predicates, then checks the body with both the
enclosing trait/implementation constraints and the method constraints.
For an override of a method on `Read[A]` with `where A: Extra`, the
implementation `Read[i32]` supplies `i32: Extra`. The reader substitutes
the trait arguments once in subjects, bound arguments, associated bindings
and nested layout expressions. An inserted argument already uses the
implementation's binder numbering. Supertraits use the same substitution.
The source-free test
`generic_methods_preserve_mixed_binders_in_defaults_and_overrides`
compares an ordinary source import with an interface-only import after
removing the provider. It instantiates `select[T, N: usize, U]` with a
bound on `U` that refers to a trait argument. A default reads the first
array element and an override reads the last.
`generic_methods_dispatch_from_a_default_to_a_client_override` also checks
inferred arguments, including the array length of a default associated
function. A default receiver method dispatches back to the client's
implementation. Both paths use ordinary static trait selection.

Public named structs and closed enums share the interface-local `nominals`
table. Publication interns each declaration by its defining module and
definition ID after alias normalization. A declaration carries its name,
interleaved type and `usize` binders, predicates and kind. The declaring
module supplies normalization, array lengths and discriminants. All
declarations share one generated namespace. Synthesized generics, function
parameters, pattern bindings and block locals use the reserved `nia_query_`
prefix so names such as `G0` and `arg0` remain available. Distinct types with the same
public name conflict even when their fields match. Private types, tuple
and `extern` structs and open enums cannot enter this table. Client-side
specialization gives these types no stable native layout or calling
convention guarantee.

A `nominal_type` consumes arguments in declaration order. The resulting
type retains its slot and those arguments. A struct contains an ordered
list of named field type programs. A `struct_field` checks the
receiver slot and field index, then substitutes the receiver arguments
once into the field type. A `struct_literal` consumes the instantiated
type and all initializers. Its field indices must be a permutation of
the declaration indices. They preserve evaluation order even when an
initializer names the last field first. The reader checks each substituted
type against its value. Tuple access uses a distinct `tuple_field` operation.
An enum records the integer backing and up to 256 variants. Each
variant has a unique name and evaluated tag, a unit, positional or
named payload descriptor, and one type program per payload field
(up to 64). Native and template declarations use the same sign-magnitude
tag and payload descriptors. The reader checks representability for the
index target, unique field names and exact arity. An `enum_variant`
consumes the instantiated type followed by its payload in checked IR
order (declaration order). The reader verifies the slot, variant index
and substituted field types. An `enum_cast` checks the enum slot and
integer destination. Conversion reads the discriminant using the
backing integer's width and signedness.

Each `block`, `match`, `while`, `for_range` or `loop` saves the enclosing operand stack and
the length of the current argument list. All scopes count towards the same
depth limit. The arguments begin with the function parameters, including
the receiver if present. Local indices extend this prefix in declaration
order. Each scope restores its own prefix and stack when it ends. The
reader rejects crossed or missing terminators and extra operands.

Each `let` in a block consumes exactly a type and a matching initializer
value. The mandatory `mutable` flag declares the local's write permission.
The binding becomes visible after its initializer. A block that falls through
supplies one tail value to `end_block`. Unit blocks without a tail supply
the empty tuple. A direct `return`, `break` or `continue` closes the current
path. Only the matching scope terminator can follow it. A `return` takes
one operand of the enclosing function's result type. This includes an
empty tuple for a bare return and uses the instantiated result type in
an implementation method.

A `while` consumes a boolean guard before opening its body. The generated
loop evaluates that guard before each iteration. A `loop` has no guard.
The reader requires a statement boundary at entry and a unit or diverging
body at `end_loop`. The loop body has its own local prefix. A `break`
exits the nearest enclosing loop body and a `continue` restarts it.
Neither can target the loop from its own guard. A `while` can fall through
without executing its body. An unconditional loop can fall through only
if a break targets it. Loops append a statement to the enclosing block
and leave its operand stack empty. A diverging loop can end a function
directly.

A `for_range` opens a loop body and closes with `end_loop`. Its mandatory
`range` field selects `exclusive`, `inclusive` or `from`. The first two
consume a start and an end of the same integer type. The last consumes
only a start. Bounds evaluate once, in order, in the enclosing scope.
The mandatory `bind` flag adds one read-only item of that type to the
body's local prefix when true. A wildcard adds no slot. The item remains
visible to deferred actions in the body and disappears at `end_loop`.

The publisher checks that the resolved iterator is the matching
`std::iter::range` type with that integer argument. The client emits a
range loop using its toolchain's iteration protocol. This preserves
checked stepping at the integer maximum and the original jump targets.
General iterator implementations and stored range values are outside
this operation.

A postfix `defer` consumes exactly one unit or diverging expression at a
block statement boundary. It binds names using the current local prefix.
Evaluation waits until the block exits, including evaluation of assignment
indices and right operands. The writer wraps a deferred assignment or
discard in a unit block. Each iteration registers only the actions it
reaches. Those actions run in reverse order on normal completion, return
and loop jumps. A transfer from a cleanup replaces the pending exit.
Earlier actions still run for scopes that the new destination leaves.

Registering an unconditional transfer leaves subsequent statements
reachable. It can supply the only exit of a block. A later break through
that registration cannot make an unconditional loop fall through. A
break on an earlier path or inside a nearer loop keeps its own target.

The reader tracks paths that transfer control separately from value
operands. Branches that fall through must agree on one type. An `if`
or exhaustive `match` with no such branch also transfers control.
A transfer cannot become an assignment target, a type or a data operand.

The reader derives write permission from the live local or receiver.
Field, tuple and array projections preserve it. Ordinary parameters,
pattern bindings, calls, constructed values and block, conditional and
match results cannot serve as writable storage. An `assign` consumes the
destination followed by a value of the same type. A `compound_assign`
retains its arithmetic operator and requires its output to match the
destination. Equal numeric scalars use the intrinsic result type. Other
operands require an explicit bound and matching `Output`. The generated
code retains one assignment, so each index is evaluated once before
the right operand. A `statement` consumes a unit value and a `discard`
explicitly ignores a value. Each statement starts and ends with an empty
operand stack and executes in source order.

A `match` consumes an enum value once. Each `arm` has an explicit variant
pattern with a binding mask in payload order, or a final wildcard. Bound
fields occupy local indices for that arm only. Each arm starts with an
empty operand stack and must leave one branch result. The reader rejects
duplicate, unreachable or missing cases and conflicting value types. `end_match` pushes
the result of the selected arm.

The postfix `if_else` operation takes a boolean condition and two
branch results. An omitted `else` contributes the empty tuple. The
decoder builds expressions for both branches.
Only the selected branch executes, including its local initializers.
The `and` and `or` operations require two booleans and preserve Nia's
short-circuit evaluation. `not` requires a boolean or a `Not` bound.
The `compare` operation records one of `eq`, `ne`, `lt`, `le`, `gt` and
`ge`. Equality accepts matching scalars and fieldless enums. Ordering
accepts matching numeric types and characters. Other operands require a
unique `Eq[Rhs]` or `Ord[Rhs]` bound on the left operand. The client
selects its implementation at specialization.

Reachability starts at public functions. Follow signatures, type programs,
bounds and checked bodies through nominal types, traits, implementations
and private helpers. A nominal predicate can bring in an implementation
that calls a helper returning another type. The reader rejects detached
groups, direct call cycles and recursive field dependencies, including
cycles through variant payloads. A type program cannot execute runtime
operations. Each declaration table holds up to 256 entries and each
struct up to 64 fields. Regenerate development indexes that used the
old struct table. The native ABI epoch is unchanged.

Generic function bodies use a bounded expression set. Their types include
primitives, type parameters, tuples, arrays, named structs, closed enums
and associated type projections. The encoder handles scalar literals,
parameter reads, direct calls, trait dispatch, tuple and named struct
construction and projection, enum operations above, indexing and supported
arithmetic. Match arms require one pattern and an expression, block or
direct control transfer. Nested payload patterns, general iterators,
closures, pointer indexing, writes through explicit pointer
dereferences or globals, bitwise assignments and shift assignments remain
outside this subset. The closed native export classifier has a separate
value-type contract.

Each sequence allows up to 256 operations and depth 32, including after
substitution. Tuples, binders and parameters each allow up to 64 entries.
Each set of predicates allows 64 bounds in total, counting direct bounds
and inherited edges, including repeated paths to the same supertrait.

The source-free CLI regression `source_free_template_instances_canonicalize_const_arguments`
compares cold clients that instantiate one template with `N=4`, with both
`N=4` and `N=3+1`, with `N=4` and `N=3`, and with `i32` and `u32`. On Windows
x64 and Linux x86-64, equivalent constants produce the same
monomorphized-instance count, while a distinct length or scalar type adds one
instance. All clients execute and check their results. This covers these
closed const and scalar cases. A collector-level regression also rejects a
`usize` instance value outside an explicitly supplied 32-bit target width.
`source_free_template_instances_canonicalize_on_i686_target` additionally
publishes an interface-only template and compiles, links and runs source-free
clients for `x86-unknown-linux`. `N=4` and `N=3+1` share one instance, while
`N=5` adds one. This exercises the 32-bit target layout through the full client
pipeline on Linux. The
source-free CLI regression `source_free_template_instances_preserve_distinct_trait_witnesses`
uses the same receiver type with two `Select[Output]` implementations and
distinct `i32`/`u32` output witnesses. Both calls execute, and the second
concrete template specialization adds one instance on Windows x64 and Linux
x86-64. Together, these checks cover 32-bit and 64-bit target execution and
witness choices carried by distinct generic arguments. They do not compare
emitted symbols across different targets, establish an explicit witness
component independent of the generic arguments, prove prebuilt generic object
reuse, or provide process-unique instance ownership.

The CLI test `provider_impl_edits_match_clean_specialization_and_diagnostics`
keeps the client, template and import path fixed. It publishes the trait
without an implementation, adds one, changes its associated result to an
incompatible type, restores a compatible implementation with a different
body, then removes it. Each release runs with a fresh cache and twice with
one cache shared across releases. Successful edits must miss the previous
executable entry. A repeat must restore the deleted executable and return
the same value as a clean build. Rejections must leave no executable and
reproduce the full diagnostic, including the call's byte range. This checks
the visible result of changing the interface. It does not establish which
individual semantic facts can be retained across that edit.

The current library format does not carry prebuilt generic-instance objects.
The optional native objects currently reused when source is available are
compiler work products from the persistent codegen cache. Reuse requires the
expected fingerprint set and a valid payload checksum. A corrupt entry is
retired. An invalidated entry is treated as a miss. In either case, code
generation rebuilds the object from the checked program.

The declaration fingerprint of a codegen unit includes referenced enum
definitions and the layouts of their concrete instances. It covers the
backing type, variant identities and discriminants, payload types, tag
layout and field placements. Fingerprinting waits for the owners of
nested payload types so module identities are stable across different
publication orders and toolchain relocation. Symbolic payload types
need no concrete instance at this step. Lowered integer comparisons retain their
variant dependency even when the result type no longer names the enum.
Changing only a discriminant must invalidate an object that embeds it,
including when a client specializes an imported template. Changing an
unreferenced enum's tag leaves this fingerprint unchanged.

Each native object, including compiler builtins, gets its own LLVM target
machine. This keeps section retention local to the module that declares
`llvm.used`. A worker can reuse its target machine for pre-link bitcode.
The section layout identity excludes objects cached before this isolation.
Archive and executable restore checks include it too, since a cache hit
can bypass the individual object lookups.
This recovery does not apply to a declared static or shared library artifact.
Those artifacts are mandatory for native imports, and a digest mismatch fails
link planning. Source-free clients can consume checked templates from an
interface-only library, which does not declare a native artifact.

Template supply includes the transitive closure of direct top-level calls
across resolved modules. The entry module supplies the public roots.
For each callee the producer reads definitions, signatures, checked bodies,
type normalization and array lengths from its defining module. Two helpers
with the same name in different modules occupy distinct slots. Only the slot
reference crosses the index boundary. The producer sorts selected names before assigning
slots, then adds each referenced definition once in deterministic discovery
order. Only selected roots carry public names. All other slots receive
compiler-owned private names, including unselected public functions.
Reordering the table after extraction would invalidate call targets.

Calls consume type arguments, symbolic constants and runtime operands.
The reader checks their counts, reconstructs the callee's declared binder
order and substitutes once into parameter and result types. The expanded
types are checked in the caller's scope under the same size and depth limits.
The generated calls preserve runtime evaluation boundaries. The reader rejects
missing slots, unreachable private definitions and cycles before generating
bindings. The table holds at most 256 definitions and shares the library's
entry budget with native exports. Private visibility does not conceal the
implementation from a reader of the index.

An interface-only library has no native artifact. In a mixed library only
closed functions enter the native query table. Changes to a template affect
the generated module and invalidate client code independently of runtime
entry compatibility. Generated bindings enter the same executable fact
cache as ordinary source modules.

### Persistent function facts

The frontend namespace includes the running compiler image and resource
compatibility fields. Rebuilding the compiler with different bytes makes
old certificates, facts, objects and link results ineligible for reuse,
even within one protocol epoch. Moving an identical image preserves this
part of the key. If the image cannot be read, the compiler limits reuse to
the current process. Historical client requirements have a separate
compatibility check and can outlive the producing compiler.

The reachability pass can restore a function's complete semantic facts
before checking the remaining functions. The key combines the owning
module's exact source and definition, the declaration manifest and
resolution graph, the provider demand set and the frontend namespace.
Settlement stages the latest candidate per function until convergence.
Graph growth can leave a valid function untouched while changing the
program fingerprint. Publish that function under the inputs that produced
it. A later failed or unsupported check cancels its pending publication.
Local bindings use definition sites, node maps
use the current source revision and types use the frontend type graph.
The key participates in the payload checksum. A corrupt entry is retired
and a verified mismatch is replaced after recomputation.

Calls and function references carry stable definition paths and ordered
substitutions. Instance requests retain their owner and span. Trait calls
preserve both trait and method const arguments. Builtin operators use
their method tags even when the method name never appeared in the source.
The ordinary reachability pass consumes the restored references and
selects witnesses in the current program. Adjustment chains must connect
in order. Closure conversions recover identity from the source type.

Each record lists its function's sorted provider demand fingerprints.
The loader snapshot must supply every demand. Restore both the aggregate
set and the per-function ownership map so later invalidation can discard
the right facts. A hit cannot satisfy an outstanding loader request.
Module-local diagnostics keep their labels, suggestions, order within the
function and owner. Body checking applies the same error rule on replay
to reject execution of an invalid body. Explicit source paths, related
locations in other files and cause links require a fresh check because
the other source can move without a declaration change. An unowned
diagnostic or demand, a global inference issue or an initializer failure
prevents publication for that batch.

Typed const computations preserve operand types, operation spans, ordered
match arms, lazy failures and resolved calls. Only operations in the exact
owning source are portable. Callee definitions use stable module paths.
An associated constant records the subject, trait identity, ordered type
and const arguments and member. Rebinding resolves definition paths and
types in the new session. The source module owns the term and its spans.
Witness selection uses the requesting module during checking and the
settled program during executable specialization. This allows a client
implementation to determine a length in a dependency signature without a
reverse import. The interpreter still decides which operands execute
after substitution.
Verification compares encoded fingerprints as well as semantic equality
because type identity ignores source locations. A source-backed expression
uses its syntax site and must be present in the current module's type
lowering on both write and read. Synthetic handles, foreign operation spans
and computations exceeding the depth or count limits fall back to checking.

The module pass still handles initializers and const evaluation. A function
owning a local static also produces module-level initialization facts, so
the pass checks it again even when other functions in its module hit.
Final lowering and flow checks use the current program. Restoring a fact does
not mark its lowering as verified.

Resolve delivery semantics before choosing an optimization. Construct the
instance key from definition, receiver, ordered types and typed const values,
implementation choices, projections and observed context. Preserve symbolic
binders until capture-free substitution. Normalize closed values at target
width so `Holder[3+1]` and `Holder[4]` agree. Do not let weak link order
resolve contradictory witnesses.

Ordinary templates specialize in the client. Select an exact prebuilt instance,
then a matching local object, then generate from the template. Select one
strong owner per image including related closures, statics, tables and
address-bearing data. Private copies across images carry no address equality
promise. A process-unique instance needs a shared owner or explicit host state.
Prevent inlining, constant propagation and LTO across a replaceable entry
unless the publisher explicitly allows copies and accepts their old behavior.

Shared delivery requires an explicit, separately verified operation set.
For `read[T]` pass result storage, source address, a descriptor for T and a
witness binding Source, the selected implementation, T, Item and a get adapter.
Pass only required operations and borrow descriptors for their stated lifetime.
Adapters preserve argument copies, result alignment, error channels, evaluation
order and caller location. The client supplies already selected projections
and typed constants. No runtime implementation search occurs. Reject a shared
body requiring unavailable compile-time choices or observable layout
specialization at the responsible expression. Keep static specialization
available. A private algorithm with no shareable implementation must enumerate
the supported closed instances or expose an explicit dynamic interface.

## Binding and replacement

Static planning extracts the exact member closure, including mandatory extern
roots, before checking duplicate definitions and unresolved references. A
retention marker inside an unselected member cannot force extraction. Distinguish
COFF static and import libraries. Dynamic images hide internals and export a
target C query symbol derived unambiguously from the full library identity.
Validate the actual supplying image. Use PIC and a series-specific SONAME on
ELF, named exports and matching import library on Windows, and a versioned
install name with controlled rpaths on Darwin. Explicit plugins use local
handles and trusted deployment paths. Bare environments need a static or host
adapter. Libraries supply no process startup and declare required system,
runtime, trap and stack services.

The publication API checks the driver's CPU level and the request's startup
mode before gathering roots or reading the declaration. Only the target
baseline and bare runtime are accepted, including for template packages.
Bare disables executable startup injection. It does not rule out references
to external services from the provider.

Every index and saved requirement carries the same mandatory
`execution.services` table. The library ABI has one supported policy for
each of the first three services. A reader rejects unknown fields, missing
policies and unsupported values. The query compares all four tags before
returning a size, writing slots or updating a dependency traversal budget.

| Field | Stored value | Query byte | Contract |
| --- | --- | --- | --- |
| `startup` | `bare` | 1 | No injected executable startup |
| `trap` | `direct` | 1 | Failed checks that remain in native library code trap without reporting or unwinding |
| `allocator` | `explicit` | 1 | No implicit heap or host allocator supplied by the compiler |
| `stack_probe` | Target and artifact dependent | 0–2 | See the ownership table below |

The first three bytes reserve zero for an unspecified policy, which is
invalid. The table describes compiler obligations. It neither lists every
external symbol nor grants a consumer permission to free a producer's
storage. An explicit callback, a native import or a provider-owned destroy
operation still needs its own contract. Code instantiated from a template
in the client follows the client's code generation settings.

On Windows, LLVM can introduce `__chkstk` calls after semantic reachability
has been computed. Each final Nia image supplies the toolchain probe for
its own architecture. A freestanding executable roots it through startup.
A DLL roots the same definition through a private static in the generated
query module, without process startup, a CRT import or an extra export.
The reference retains the symbol only. Calling it as an ordinary C function
would violate the target's register convention. The query's module aliases
are private to its generated source. A static archive leaves its probe
references for the executable or shared image that links it. A non-Nia
linker host consuming an archive must supply the target's probe as needed.

The mandatory `execution.services.stack_probe` field records which image must
supply this service. The target selects the probe ABI. Windows x64 passes
the size in bytes in RAX and Windows ARM64 passes it in 16-byte units in
X15. The toolchain maps that ABI to a runtime module. Neither the name of
a module nor a symbol to call is taken from the index.

| Stored value | Query byte | Responsibility |
| --- | --- | --- |
| `none` | 0 | No Nia probe obligation for Linux, Darwin or an interface-only package |
| `final_link_chkstk` | 1 | The Windows archive leaves the probe to its final executable or DLL |
| `image_chkstk` | 2 | The Windows DLL retains its own implementation |

The field expresses an obligation even when a particular object needs no
probe call. A DLL built from an archive records `image_chkstk` for itself
and keeps `final_link_chkstk` in the archive's dependency requirement.
The reader checks the index against its target and artifact kind. Saved
client and dependency requirements must describe a valid native role for
their target. Replacement checks compare that role with the candidate's
actual role before linking. A Windows archive and a DLL cannot replace
each other under an existing requirement. On targets with no probe
obligation this check permits either native delivery mode. Missing or
unknown fields require regeneration of development artifacts and client
records. There is no implicit default for an old index.

Bare runtime checks that survive optimization trap directly. They do not
request a host reporter. Explicit external functions, including allocation
callbacks declared as external symbols, follow native linkage. The compiler
does not supply a default host allocator. In both Debug and Release an
archive can leave a required function unresolved. A shared publication
must resolve its native references at link time, before any client can
query the image. The service regression inspects the archive for two
explicit imports and checks for unexpected references to `__nia_trap` and
the C heap routines. It verifies rejection of the shared image when
neither service is available. A second test supplies both definitions in
the shared image, checks the bundled archive's saved service requirement,
removes the original archive and calls the linked code from a new client.

The linker plans the export policy and any ELF version script. The driver
stages auxiliary files outside the distribution and invokes the linker
through the same bounded process runner used for executables. On Windows,
large COFF command lines keep LLD driver selection outside the response
file. Failed links preserve the linker's diagnostic and discard the private
publication stage.

Nia uses the same COFF image options for executables and DLLs. A zero
timestamp keeps the build clock out of the PE header. Section collection
removes unused sections and identical code folding is disabled to preserve
the addresses of distinct functions. The Windows cross-build test compares
the DLL, import library and sealed index from two publications with the
same inputs for each architecture. This check covers repeated publication
in one checkout. It implies no address stability across processes.

Each index and client requirements record, including a requirement embedded
in a dependency, has a mandatory `execution` table. Its `cpu` is the target's
baseline LLVM CPU name. The `features` field contains Nia's stable 32-bit
baseline CPU feature mask. Only targets with
a specified deployment floor have `minimum_os`, a major.minor string derived
from the same target description as the linker. The reader reconstructs
the baseline from the selected target and rejects any difference. This
checks agreement on the compilation target. It does not probe the running
machine, authenticate an image, or negotiate optional host services.

Artifact roles come from the checked index. ELF and Mach-O static archives
use `.a`. A COFF static archive uses `lib<query-symbol>.lib`, while the
Windows shared image uses `<query-symbol>.dll` with the distinct
`<query-symbol>.lib` import library. The file extension alone does not select
the role.

The native library bootstrap uses the following C signature.

```c
uint32_t query(const uint8_t *request, size_t request_len,
               uint8_t *response, size_t capacity, size_t *written);
```

Keep the same image pinned across sizing and retrieval. Buffers are disjoint.
A null response with zero capacity probes the size of an ordinary table. The provider retains no
addresses and performs no user initialization. Status 0 succeeds, 1 requests
more space via written, 2 rejects identity, 3 reports a missing capability,
collector or incompatible dependency and 4 rejects malformed input. Never
expose partial slots.

A callable rejection encodes `(ordinal << 8) | reason` in the returned u32.
The ordinal is one-based in the **request's callable list**, excluding the
domain. The reason is 5 for an absent name, 6 for a changed canonical
contract or 7 for effects exceeding the requested masks. The provider checks
both length-prefixed fields against the payload and the fixed mask width
before classifying a difference. It explicitly writes zero to `written`
and leaves the response buffer untouched. A parent maps a failed child check
to status 3. An ordinal in the child's request has no meaning in the parent's
table.

The 40-byte header contains eight ASCII bytes `NIAQUERY`, epoch and kind
(u32 each, table request 0, table response 1, dependency check 2,
collector lookup 3 or dependency diagnosis 4), total
bytes (u64), record and slot counts
(u32 each) and slot offset (u64). Offsets start at the header. Each record
has a u32 kind, u32 required flags and u64 payload length. The first binds
library and target. Follow with ordered requirements or corresponding
responses and sorted auxiliary records referenced by full key. Use
length-prefixed UTF-8 keys and reject duplicates, unknown mandatory records,
missing references, overflow, overlap and trailing bytes. Requests and empty
tables use zero slot count and offset. Align response base and native slot area for
function pointers. Permit only zero alignment padding before the slots.
The table ends exactly at written. Only validated callable records may select
typed slots. Never persist process addresses. Unsupported pointer representations
require a negotiated target mapping.

The current closed-export implementation uses domain record kind 1 and
callable record kind 2, both with flags zero. The domain payload contains the
library identity, target, compiler build digest, baseline CPU name, minimum
OS (empty if unspecified), in that order as length-prefixed strings,
one byte for activation (0 absent, 1 required), four service bytes in
startup, trap, allocator and stack probe order, then the little-endian u32 baseline feature
mask. A domain mismatch
returns status 2 before sizing, slot delivery or a dependency budget update.
Each callable payload
contains the export name and its complete closed signature, including the
nominal definitions reachable from that entry. Each string starts with a
little-endian u32 byte length. Six little-endian u64 masks follow in success
return, error return, retention, success closure-capture, error closure-capture
and retained closure-capture order. The masks use source parameter indices.
Request callables appear in export-name order. The provider rejects bits beyond
the declared arity and requires every provider effect mask to be a subset of
the corresponding client mask. It validates every requested record before
writing the reply. The reply preserves the request records and appends the
native addresses in the same order. The generated binding checks the header,
record list, response size, slot offset/count, padding and every address before
using any slot. Static and shared
libraries use the same format, including runtime plugin bindings.

### Provider dependency checks

After validating the request, each generated provider checks the native
contracts it compiled against through the query symbols resolved by the
linker and loader. This happens before sizing or writing an ordinary table.
Each direct check includes the exact requested exports and effect bounds.
The child repeats the check for its own imports. A missing or incompatible
contract at any level fails the parent with status 3, zero bytes written and
an untouched response. No user entry runs during this traversal.

Kind 2 is an internal provider operation using the same domain and at least
one callable record. It never returns slots. The caller supplies an
**initialized**, word-aligned, disjoint eight-byte buffer in the response
argument with capacity exactly eight. The input consists of two little-endian
u32 values, the current depth (1 through 32) and remaining visits (1 through
65,536). On success the provider writes zero and the remaining visits after
the subtree, then reports eight bytes written. The parent checks the status,
length, zero marker and strict decrease before proceeding to the next sibling.
Failure leaves the budget buffer unchanged. This operation has no sizing
mode. The bounded traversal counts repeated paths in a diamond and rejects
exhaustion, including cycles formed by mixing independently published images.
The limits bound validation work without allocating a full reply for each
level. They do not authenticate native code.

### Locating a rejected dependency

Only an ordinary plugin table rejection with status 3 and an explicit zero
length triggers a second query. The installer keeps the same image pinned
and issues one kind 4 request with just the root domain. No result from
this operation can turn the original failure into a successful load. It
never runs hooks, requests collectors or returns slots. Successful table
queries and calls through bound slots do no diagnostic traversal.

Kind 4 repeats the check in the same order with a fresh visit budget.
Each child receives the exact domain and ordered callable requirements
of its kind 2 check, with kind 4 in the header. The response is a
word-aligned, disjoint 280-byte buffer. Initialize the first eight bytes
as for kind 2. Depth zero requires a domain alone and costs no visit.
Depths 1 through 32 require at least one callable and consume one visit
each. A budget of 1 through 65,536 is required on entry. The installer
starts at zero depth with 65,536 visits.

A direct callable rejection still returns its ordinal and reason with
zero bytes written. Only the immediate parent interprets that ordinal,
using the keys in its own outgoing request. It returns status 0 with an
inline detail and stops at the first mismatch. Ancestors forward the
validated detail without interpreting the ordinal again.

| Offset | Field |
| --- | --- |
| 0 | Little-endian u32 reason 5, 6 or 7 |
| 4 | Little-endian u32 remaining visits |
| 8 | Identity length in bytes (u8) |
| 9 | Export name length in bytes (u8) |
| 10 | Identity followed by export name, without terminators or padding |

The reported length must equal ten plus both byte lengths. Each identifier
starts with an ASCII letter and contains at most 64 ASCII letters, digits
or underscores. The identity has three such components separated by dots
and a final dot followed by the exact decimal protocol epoch. The detail
contains no process address. A forwarded detail must account for at least
the child and one descendant within the depth and visit limits. Parents
isolate child writes in scratch storage and validate the result before
copying any bytes. If no mismatch is found, status 0 carries just the
eight-byte kind 2 acknowledgement. A failed traversal leaves the response
untouched with zero bytes written. Exhaustion, unrecognized failures,
invalid frames and a recheck without a mismatch all leave the plugin
error as `Incompatible`. The originating provider can misreport a valid
detail. It is diagnostic information, never proof of identity or authority.

### Explicit library initialization

A native selection can name two hooks in its TOML declaration.

```toml
[lifecycle]
init = "start"
shutdown = "stop"
```

The provider defines `pub fun start() bool` and `pub fun stop() ()`. Both
must be distinct, closed, untracked Nia definitions in the entry module.
Keep them out of the export and template lists. Interface-only packages
cannot declare hooks. Hook names stay local to publication. The index,
client and dependency requirements and query domain all record the effective
activation policy. A native provider inherits activation from its native
call dependencies even when it has no hooks. A template-only edge adds no
startup work to its publisher. Adding or removing the effective requirement
breaks compatibility with a previously recorded client.

Kind 3 accepts exactly the domain and one writable, aligned native word of
response capacity. A provider requiring activation returns a nonzero
collector address and a written length of one word. An inactive provider
returns status 3. Malformed requests return status 4. The operation has no
sizing mode. It only resolves a compiler-generated function. The collector
uses the same compiler's Nia calling convention and borrows a
`std::plugin::lifecycle::Plan` for the duration of the call. This internal
address is never persisted. A raw table query does not activate a library.

After successful table validation the plugin installer verifies ownership
of the slots and collector before collecting the graph. Linked clients
activate on first use of a slot. Their `isCompatible()` probe has no hook
effects. Provider bindings join the outer transaction, so a hook can call
its already initialized dependencies. Siblings are visited by module name.
The installer reports `LoadError::ExportMismatch(detail)` for a valid
callable rejection. `detail.library.bytes()` and `detail.name()` borrow
owned copies of the identity and export name expected by the requesting
client or the provider that recorded the failing dependency.
`detail.difference` is `Missing`, `Contract` or `Effects` from
`std::plugin::ExportDifference`. Only an in-range ordinal, a recognized
reason and an explicit zero length qualify. The client never reads a name
or address from a rejected response. A transitive mismatch requires a
separate successful diagnostic response as described above. Invalid
replies, unclassified failures and invalid collectors or plans yield
`Incompatible`.
Reentering a loading binding or encountering a reserved dependency returns
`Busy`. A hook returning false yields
`LoadError::InitializationFailed(identity)` after rollback. The generated
adapter for the failing provider copies its own canonical
`publisher.name.series.epoch` into a `std::plugin::LibraryIdentity` on the
failure path. This identifies the dependency even if it was reached through
another plugin or an archive. The identity owns its bytes and survives
image release and later retries. `identity.bytes()` borrows that value,
so keep the value alive while reading the slice. The maximum is 205 bytes
(three 64-byte identifiers, three dots and ten decimal digits for the epoch).
The compiler-facing initialization callback returns `LoadError!()`. The
user-defined hook still returns `bool`. The activation plan stores no
diagnostic strings. Activation errors never use the query status word.
These failures leave slots unpublished and permit a fresh attempt. Linked
calls trap on unsuccessful binding, including contended first activation.
Initialize such linked entry points before sharing them across threads.

The activation runtime in `std::plugin::lifecycle` gathers a bounded plan
before running any hook. It identifies each node by its image-local atomic
state word. Repeated visits must agree on both hook addresses. It reserves
every uninitialized node first, skips already committed nodes, and fails
on contention or reentry. A failed attempt runs cleanup only for its own
completed initializers in reverse order before releasing reservations.
The failing initializer owns its partial work. No successful binding is
unloaded by this mechanism. The plan holds up to 256 distinct hook pairs.
The depth and visit limits match dependency validation. Multiple linked
copies of an archive can have independent state in different images.
Rollback assumes hooks return normally and keep no outstanding work or
references to a rejected image. There is no exit-time shutdown facility.

### Runtime plugins

With `--plugin`, the compiler generates the same typed wrappers from the
shared index but takes the query address from the selected image. The
binding requests all indexed exports at once. Each binding owns a single
state word and a private slot array. An acquire-release compare-exchange
claims the empty state. Concurrent and reentrant attempts return `Busy`.
The installer writes slots only after validating the entire reply. A
release store publishes readiness, and every wrapper acquires that state
before reading its slot. Failure drops the loader reference before making
the binding available again. A successful binding cannot be unloaded or
replaced in this process.

The binding contention test runs the installer on the calling thread and
attempts another load both from inside the installer and from a second OS
thread. It checks `Busy` on both attempts, first on a failed installation
and again on retry. An observer thread starts before the installer writes
its result, waits for readiness, checks the result and `AlreadyLoaded`, and
calls a real export through a separately generated plugin binding. The
test runs on Windows x64 and Linux x86-64. Both Darwin clients cross-link.

The standard library opens a trusted absolute path. Windows limits DLL
dependency search to the image directory and System32 and verifies the
module containing the query address. Darwin uses `RTLD_FIRST` with local,
eager binding. Linux compares the glibc link maps for the handle and the
resolved query because `dlsym` also searches dependencies.

After validating the reply and before copying the first slot, the generated
plugin installer checks every returned address against the owner of the
resolved query. Windows uses `GetModuleHandleExW` with an unchanged reference
count, Linux uses the link map from `dladdr1`, and Darwin compares the image
bases from `dladdr`. A missing owner or a different image rejects the whole
table with `Incompatible`. A provider calling into a dependency must return
its own wrapper. The loader reference stays live throughout these checks.
The regression returns a valid first slot and a final address in the client,
then retries the real provider using the same binding.

These checks concern image membership. They cannot prove that a local
address designates executable code of the promised type, or that a wrapper
will only call trusted dependencies. They apply to explicit plugin loading.
Ordinary linked calls rely on the native linker and loader for resolution.
The host remains responsible for trust in the deployment, including native
initialization and dependencies.
The shared-library deployment regression builds an index-only plugin client
with a separate working directory. On Windows x64 and Linux x86-64 it
rejects missing siblings, a changed required export and a cross-release
cycle. It also rejects querying the leaf through the parent handle. The
same process then retries successfully after removal of an unrelated export
and checks that the original leaf identity and second requested name are
still readable across two dependency edges.
The Windows x64 plugin integration suite also builds a PE forwarder whose
query resolves into a sibling dependency. It verifies that loading reports
`MissingQuery` when the address does not belong to the selected image.
The same Windows suite cross-builds shared images and source-free clients for
both Nia Darwin targets. Mach-O inspection checks architecture, the `@rpath`
install name, the query-only export, the client's dylib dependency, and
`@loader_path`. A separate static-library fixture lists the actual Mach-O
archive members, checks for one query-symbol owner, and links a source-free
client for both architectures. These checks verify production and link inputs,
not execution by `dyld` or Darwin loader ownership.

The static archive integration fixture also inspects COFF and ELF archives
with the target's archive/symbol tools. The publisher emits separate compiler
builtins and query linkage units, so the fixture requires exactly those two
object members, one definition of the query root, and preservation of a
transitive unresolved `host_service` reference. The Darwin cross-build
fixture checks the same member set and query owner for both architectures.
Two independently built source-free clients consume separate roots from the
same index and archive. Both roots reach one private helper, which preserves
one unresolved `host_service` reference. The test proves a missing service
fails at link time and each client's definition satisfies the archive and
runs. Mapping the same identity twice under separate aliases in one client is
rejected before link planning, which prevents duplicate strong owners. The
regression uses two separately published archives from different directories
that claim the same identity and provide different implementations. Its
diagnostic names both aliases, so the conflict is visible before archive
resolution. This verifies identity-level conflict rejection and archive
granularity for these fixtures, not arbitrary multi-root archive extraction,
package dependency diamond resolution or per-instance ownership.

Backend lowering also assigns one deterministic owner to semantically equal
generic enum layout instances discovered from multiple modules. The owner uses
normalized source identity and module name. Conflicting physical layouts for
the same normalized instance produce an invalid-backend diagnostic instead of
leaving code generation to whichever module publishes last. A crate-level
regression covers equivalent generic arguments represented by distinct
module-local interned types and a conflicting-layout negative case. This
validates layout ownership at the lowering boundary. It does not establish a
cross-package enum object or address-identity guarantee.

Static initializer function references use the owning global's
`arg_module_id` for generic instance identity, including through nested
aggregates and address temporaries. An ordinary static uses its defining
module as that context. Backend validation and LLVM emission consume the same
context, so function-instance lookup cannot silently switch to the function
definition's module. Backend IR covers a generic global instance whose
argument module differs from its definition module, and a source-level
cross-module static covers ordinary global emission. This establishes lookup
consistency for these cases, not a process-wide address-identity promise for
private generic instances.

The Linux plugin suite also uses native constructor/destructor markers around
the selected image. A rejected query must run the image destructor before the
binding becomes retryable, including across repeated failed loads. The Windows
x64 suite uses a DLL whose first query fails and whose next query would return
a valid table. Repeating the load must fail again, which proves the first
failed attempt released the image and the retry starts from a fresh mapping.
A successful binding must keep the image mapped while its validated function
slot is in use. Linux and Windows fixtures call the slot again after the client
has waited while remaining alive. These tests cover Linux and Windows failure
release and process-lifetime pinning. The separate diamond regression uses
an independent event log to test initialization order, rollback, retry and
reuse of a committed leaf. No explicit unload operation or safe teardown of
in-flight calls is currently provided.

Validate the old client's actual roots for binding. Validate every supported
historical promise for release. For each reachable key require the same
physical and nominal record and ordered dependencies. A replacement may
narrow possible effects, weaken preconditions or strengthen guarantees only
where a refinement rule exists. Otherwise require equality. Reverse the
comparison at every callback, since an old client implements that side.
Visit each (key, direction) once. This terminates even for recursive records
used in both roles. Added independent exports are allowed. Recheck source
ambiguity on recompilation.

Validate dependencies, CPU and minimum OS before publishing local slots.
Initialize once in dependency order outside loader locks. Reject cycles and
reentry. On failure unwind completed initializers in reverse order. Publish
the complete table atomically. Native constructors may already have executed,
so this assumes trusted code. By default pin until exit. Explicit shutdown
must drain tasks, callbacks, borrowed views, allocators, objects, tables and
static references before reverse teardown. Keep the image pinned on uncertain
ownership. Ordinary replacement takes effect on next start.

## Reuse and acceptance

Record each query's actual reads including negative lookups, conditional
branches, candidate scopes, provider routes, embedded files, package identity
and evaluated constants. Replay provider demands only when the owning target
enters the graph. Keep pending work until settlement. Require matching check
scope, roots and diagnostics. Recompute when evidence is incomplete. A private
body edit can invalidate its object without changing its users. A new impl,
changed escape relation or changed public constant can invalidate callers
even with identical physical signatures.

Object reuse also checks layout, ABI, selected implementation, optimization,
CPU features, relocation mode, observed paths, compiler resources and LTO
imports. Link reuse checks ordered input contents, roots, linker, options and
imports. A complete executable hit can skip preparation for an unchanged
invocation. It says nothing about reuse after editing a client.

Before enabling distribution, compare source and source-free clients across
two projects, cold, warm, edited and relocated. Exercise corrupt records,
missing templates, multiple series, both upgrade directions, distinct builds,
epoch rejection, differing CPUs, all optimization levels and LTO. Run native
two-way calls on every supported target including tags, alignment, indirect
returns, omitted values with side effects, callbacks and shutdown races.
Compare diagnostics and locations as well as output and work counts. Semantic
behavior across versions still requires publisher regression tests.
