# Compiler Architecture

This document describes how the compiler is put together: the pipeline, the
query model, crate layering, and the data flows that cross crate boundaries.
Each crate's own responsibilities and internal rules are documented in its
crate-level rustdoc (`crates/<name>/src/lib.rs`, or `src/main.rs` for the
`nia-cli` and `nia-lsp` binaries); the [crate index](#5-crate-index) below
gives a one-line summary of each.

Related documents:

- [Language reference](../reference/language.md) for language semantics.
- [ABI reference](../reference/abi.md) and [ABI Internals](abi-internals.md)
  for representation and symbol rules.
- [Build system internals](../../crates/nia-build/README.md) for `nia build`.
- [Language server](../../editors/README.md) for `nia-lsp` behavior.
- [Contributing](contributing.md) for engineering rules and review policy.

## 1. Overview

The compiler is a typed query graph with explicit lowering boundaries. Each
crate owns one kind of data, accepts only the inputs it needs, and produces
immutable tables that dependent queries consume explicitly.

Architectural goals:

- keep syntax, name resolution, typing, layout, lowering, and codegen separate;
- centralize compilation identity and semantic storage without giving analysis
  crates unrestricted access to mutable global state;
- pass data through typed ids, immutable tables, and diagnostic lists;
- keep AST as syntax, not as the long-term semantic storage format;
- use `ModuleId`, `DefId`, `LocalId`, `TyId`, and `GlobalDefId` for identity;
- make every phase independently testable;
- use typed backend IR as the backend boundary;
- keep compile-time value checking distinct from static storage checking.

Forbidden patterns:

- one pass that collects definitions, resolves names, infers types, and emits
  code;
- long-lived references between AST nodes;
- string concatenation as the only symbol identity;
- analysis phases mutating unrelated entries in a shared world table instead of
  going through typed store and query APIs;
- bypassing existing phases for temporary features by reinterpreting AST in the
  backend.

## 2. Compilation Pipeline

The whole-program query flow:

```text
source files
  -> lexer
  -> syntax grammar / green-red tree
  -> AST lowering
  -> module item tree
  -> active item surface
  -> definition collection
  -> using graph / using aliases
  -> type name resolution
  -> type lowering
  -> item signatures
  -> ABI check
  -> type normalization
  -> trait solving
  -> value path resolution
  -> local name resolution
  -> constructor generic-argument check
  -> const value checking
  -> layout computation
  -> static initializer check
  -> flow check
  -> body check
  -> escape check
  -> function lowering and optimization
  -> executable reachability
  -> monomorphization
  -> backend lowering
  -> LLVM codegen
  -> LLVM IR / object / executable
```

The driver requests top-level query products. Individual crates do not load
files, schedule whole-program work, or call later backends. The arrows are
dependency directions, not execution order.

The pipeline is organized into product layers. A later layer consumes the
products of the preceding layer; it does not reinterpret their source
representation:

```text
+-----------------------+    requests     +--------------------------------+
| CLI and driver        | --------------> | Query session                  |
| nia-cli / nia-driver  |                 | nia-compiler-query / nia-query |
+-----------+-----------+                 +--------------------------------+
            |
            v
+-----------+--------------------------------------------------------------+
| Source and declaration products                                          |
| source -> tokens -> syntax/AST -> ItemTree -> Defs/Imports               |
|                                      -> TypeResolution -> Signatures     |
+-----------+--------------------------------------------------------------+
            | typed handles and declaration facts
            v
+-----------+--------------------------------------------------------------+
| Semantic products                                                        |
| TypeLowering/Normalization -> Value/LocalResolution                      |
| ConstCheck/Layout/ABI -> BodyCheck -> SemanticFacts + BodyIr             |
+-----------+--------------------------------------------------------------+
            | checked IR and executable facts
            v
+-----------+--------------------------------------------------------------+
| Native products                                                          |
| FunctionIr -> Reachability -> Monomorphization -> BackendIr -> LLVM/link |
+--------------------------------------------------------------------------+
```

The shared objects crossing these layers are handles and immutable products:
`TypeStore` supplies canonical `TyId` values, `nia-sema-ir` supplies semantic
facts, and `nia-query` records dependency edges. No layer receives a mutable
global compiler context.

For one declaration, the product flow is:

```text
AST StructItem
    | source shape and spans only
    v
DefCollection(Point -> DefId)
    v
ItemSignatures(Point fields -> TyId(i32))
    v
TypeLayout(Point -> size, alignment, field offsets)
    v
Backend aggregate metadata
    v
LLVM struct, global, or parameter representation
```

A definition can occur in several products, but each product owns a different
fact. A signature owns declared types, layout owns representation, and code
generation owns LLVM handles.

### 2.1 Optimization Policy

Optimization is configured separately from the phase graph. The CLI accepts
`-O0`, `-O1`, `-O2`, `-O3`, `-Os`, `-Oz`, and `-O` as `-O2`. These levels are
lowered into an `OptimizationPolicy` before query execution, and the policy is
threaded through compiler-query, backend lowering, and LLVM codegen.

Optimization levels are user-facing presets that expand to a policy matrix with
separate decisions for CFG simplification, constant folding, dead-code
elimination, local copy propagation, inlining, specialization, monomorphized
instance deduplication, and size preference. `nia-opt` owns this declarative
matrix.

| Level | Meaning |
| --- | --- |
| `O0` | Only required canonicalization. |
| `O1` | Cheap, local, low-risk cleanup. |
| `O2` | Normal optimized mode: full CFG cleanup, function-local data-flow analyses, ordinary DCE, normal inlining, instance deduplication. |
| `O3` | Performance-aggressive: more compile time spent on inlining, specialization, and cross-function reasoning. |
| `Os` | Size-oriented, with conservative inlining and specialization. |
| `Oz` | Most size-constrained; avoids specialization and inlining unless required or clearly size-reducing. |

Nia decides what reaches LLVM: monomorphization, specialization, backend
lowering, and Nia's own inlining run first, under the policy above. Every
module then goes through LLVM's per-module pipeline for the same level, in one
place: `nia_llvm::pipeline`, with `nia_codegen_llvm::llvm_pipeline_level` as
the only mapping from Nia levels. `O0` only promotes stack slots. `Os` and `Oz`
run the `O2` pipeline with every function marked `optsize`, plus `minsize` for
`Oz`. Executables link with ThinLTO at `O1` and above unless an LTO mode is
selected explicitly; LTO pre-link bitcode uses the same level, and the LTO
backend runs the whole-program pipeline at it. Modules are always optimized as
freestanding code: Nia never relies on a hosted C library, so LLVM may not
assume library functions or introduce calls to them.

The policy is data passed to optimization owners, not a second execution graph:

```text
-O2
 │
 ▼
OptimizationPolicy
 ├─ simplify_cfg                   Full
 ├─ const_fold                     Full
 ├─ dead_code_elim                 Full
 ├─ local_copy_prop                Full
 ├─ inline_threshold               Normal
 ├─ specialize_generics            Normal
 ├─ dedup_monomorphized_instances  true
 └─ prefer_size                    false
       │
       ├── nia-function-opt: function-local passes
       ├── nia-backend-lower: module-level passes
       └── nia-codegen-llvm: LLVM pipeline level and codegen tier
```

The policy changes optional transformations. It does not change type layout,
calling convention, symbol identity, or static-data meaning; neither does the
LLVM pipeline. Value representation is likewise fixed by the Nia ABI at every
level: a type passed directly is an SSA value in function code, and any other
type lives only in memory and is copied with `llvm.memcpy`
(`nia-codegen-llvm` `function_codegen/value.rs` owns the rule).

### 2.2 Query Execution And Invalidation

A query is identified by a typed key and registered with a storage policy. The
cache-owned policy retains an immutable `Arc` in the query slot; the
single-consumer policy transfers ownership to its consumer. Both policies live
in the same session-owned dependency graph.

```text
get(K)
  │
  ├─ cache hit ───────────────► return immutable product
  │
  └─ cache miss
       │ record parent -> K
       ▼
   execute provider
       │
       ├─ request dependencies recursively
       ├─ publish product in K's slot
       └─ record dependency edges and fingerprint

source revision changes
       │
       ▼
retirement barrier
  ├─ stop new query admission
  ├─ wait for active work
  ├─ remove retired keys, slots, and graph edges
  └─ allow new queries
```

`nia-query` owns this lifecycle. Compiler crates own query keys and products;
they do not implement cache invalidation independently. A query asking for
itself is caught on the requesting thread, and a process-wide wait-for graph
reports cross-thread cycles before a thread blocks.

Parallel work is bounded by the session's CPU and LLVM memory permits; the
budgets and admission rules are specified in the `nia-query` crate docs.

### 2.3 Crate Dependency Layers

The dependency direction is downward. A lower layer may provide data to a
higher layer but must not import a higher-level semantic or backend crate.
Crates in the same layer may depend on each other.

```text
+--------------------------------------------------------------+
| Product surface: nia-cli, nia-lsp, nia-build, nia-build-plan |
+--------------------------------------------------------------+
| Orchestration: nia-driver, nia-compiler-query,               |
| nia-loader-query, nia-loader-contract                        |
+--------------------------------------------------------------+
| Native backend: nia-linker, nia-codegen-llvm, nia-llvm       |
+--------------------------------------------------------------+
| Backend model: nia-backend-lower, nia-backend-ir             |
+--------------------------------------------------------------+
| Executable planning: reachability, monomorphization,         |
| function lowering and optimization                           |
+--------------------------------------------------------------+
| Semantic analysis: layout, ABI, trait solving, program       |
| signatures, const, static, flow, body, escape checking       |
+--------------------------------------------------------------+
| Declaration and resolution: target selection, defs, imports, |
| public surface, type/value/local resolution, signatures      |
+--------------------------------------------------------------+
| IR data models: semantic facts, const/body/function/static   |
| IR, IR names, symbol mangling                                |
+--------------------------------------------------------------+
| Syntax: lexer, syntax, AST, parser, literals, item tree      |
+--------------------------------------------------------------+
| Shared foundation: query, types, ids, source, spans, symbols,|
| diagnostics, target, compatibility, toolchain, package ids   |
+--------------------------------------------------------------+
```

The IR data-model crates sit low because several analysis crates construct or
read them: body checking produces Body IR that embeds static IR, and static IR
reuses function-IR operands. Orchestration crates assemble products across all
lower layers; they are the only crates that see the whole pipeline.

### 2.4 Compile-Time Execution

Compile-time execution spans `nia-const-ir` (the executable representation),
`nia-const-check` (typing and staging), `nia-const-eval` (the interpreter), and
backend finalization. The rules below cross those crates.

Compile-time execution adds capability requirements to ordinary value semantics.
`nia-sema::const_value_restriction` classifies normalized value types after body
checking and implicit adjustments; callable values currently require a
representation unavailable to the const engine. Direct callees are resolved
without materializing callable values. Const IR retains unavailable capabilities
as explicit nodes, so lowering one unsupported value does not abort independent
body diagnostics. The evaluator rejects execution of those nodes using the same
capability reason. An empty container or absent optional payload does not
materialize its element type.

Const IR remains an execution representation: adding a source construct requires
its execution lowering or an explicit unavailable-capability node. This does
not introduce an alternative typing rule. Qualified and omitted constructors
carry resolved aggregate or variant identities, and constructor field context
comes from declaration signatures rather than source-path spelling. Contextual
lowering expands aliases with the same recursive normalizer used by typing,
using raw foreign alias signatures to avoid depending on completed const facts.
Instantiated enum payload types supply context to nested constructors and
patterns. Local const annotations, declared global types, and the other operand
of enum equality also preserve that context. Explicit constructor prefixes
instantiate their own type and const arguments before payload context is
propagated. Aliases select the same enum declaration and instance in body
checking and const execution; qualified unit variants are values rather than
callable capabilities.

Const IR retains whether a named aggregate constructor omitted its type.
Body checking fixes that constructor's nominal declaration; an omitted
constructor takes its instantiated arguments from the current expected type.
Explicit constructors retain their written arguments. Aggregate execution uses
the prepared type facts as well, including generic union field ABI selection.

Const calls query function declarations by `GlobalDefId`, including ordinary
functions, extension methods, and trait methods. Body-local const evaluation
uses the ordinary program signature scope for this lookup. Module signature
subsets remain query inputs selected by declaration kind; a type-only subset
must never serve as the function declaration provider.

Const expression types and call instantiations share a transient facts frame.
Each evaluation root, residual computation, and function invocation owns its
frame: a source span does not identify an instance when recursive calls bind
different generic arguments. Argument typing establishes its own operand
context before execution. The function-result preparation hook propagates the
return type through the whole result expression before evaluating its operands,
including intermediate integer widths. Local initializers and arguments prepare
their own contexts, which nested block tails retain instead of overwriting them
with the enclosing function's return type. Inferring a containing call from an
operand would re-enter argument evaluation before a function frame exists.

The interpreter shares step and call-depth budgets across nested entry points.
Physical stack growth at those entry points is independent of the logical
budget, so host stack size does not turn budget exhaustion into process abort.
Stack segments execute on the same thread and preserve query-local state.

Generic field lengths become residual computations before declaration parameters
are substituted. This refinement also applies to type-only modules and foreign
payload declarations. Backend finalization roots those declarations, extends
concrete enum instance layouts, and publishes canonical type facts for closed
substituted types. Enum contracts, constructor adapters and fingerprints consume
the same facts; LLVM emission does not execute const terms.
Index publication resolves those facts through its owned write snapshot; it
must not re-enter a reader API while publishing vtables under the same lock.

## 3. Cross-Cutting Rules

These rules apply in every crate that touches the named resource. Crate docs do
not restate them.

Type store access. Every phase reads existing type handles from the
session-wide canonical `TypeStore` and publishes new primitive, nominal,
projection, substituted, or synthesized types through a module-scoped
`TypeStoreAppend` capability. No phase opens a mutable interner transaction or
borrows a module-local interner mutably.

Protocol epoch. Persisted compiler data (frontend and signature cache records,
stable metadata, backend objects, build-plan encodings) is identified by format
magic plus the release-derived protocol epoch owned by `nia-compat`. Payloads do
not carry independent hand-bumped schema or release versions.

Persistent caches. Every persistent cache (loader frontend products, compiler
signature products, driver object/LTO, archive, and linked-executable caches,
and ThinLTO backend objects) holds disposable, identity-checked records. A
record is valid only after its key, schema, compiler identity, target, and
stable source inputs have been checked; the cache is never a semantic owner.
Before publication or reuse, every namespace directory is validated component
by component beneath the invocation cache root, and records and mutation locks
are opened without following symbolic links or reparse points. A cache miss or
invalid record falls back to the in-memory query graph.

`ToolchainIdentity` describes resource compatibility (version and protocol
epoch). Development builds can have identical manifests and different
compiler behavior. `ToolchainCacheFingerprint` therefore combines that
contract with the BLAKE3 digest of the running executable. The process
reads the image once. If reading fails, a process-local random identity
isolates its cache entries. No installation path enters this fingerprint.
The loader, compiler, code generator, linker and build actions use it.
Source manifests, target settings and external tool inputs remain separate
dependencies. The image digest cannot detect changes to those files.

Loader, signature and diagnostic decoders share `nia_compat::decode`.
Byte lengths and sequence counts must fit both the format limit and
the remaining input. Counts of external source bytes are independent.
Each vector reserves at most 4 KiB from a declared count before decoding.
Larger collections grow as entries decode. Checksums, module path comparisons
and symbol lookups use slices borrowed from the record buffer.
Signature readers validate a group's frame boundaries before interning nodes,
then walk the same buffer without building a table of slices.

Each signature product stores a checksummed history per namespace, module
and item set. The filename selects a history only. Reuse also requires
the exact product key, graph fingerprint and source length. Publication
binds freshly encoded results to their original inputs. Equal bytes in
the same history share one payload through backward references. A missing
version is a cache miss and leaves the other versions intact.
Writers hold one mutation stripe across read, merge and atomic replacement.
They retain a newest-first prefix of up to eight versions within the 64 MiB
record budget. An oversized new version leaves the previous file intact.
Each update rewrites the retained history. For histories of at least 4 KiB
the writer uses fast zlib compression if it reduces the stored size. A zero
prefix introduces one complete stream, otherwise the product magic starts
the plain record. Both the stored and expanded sizes are limited to 64 MiB.
Readers reject truncation and trailing data before checking the inner
record. Retirement compares the original stored bytes. Older single-version filenames
are ignored. Eviction can require recomputation after a revert.

For insert-only products the loader skips staging and locking when a regular record already occupies
the key. For a vacant key it closes the staged file, then checks the
destination again under the mutation lock before renaming. A later
retirement can turn either result into a cache miss.

Provider plans use eight fixed slots per logical entry and loading
configuration. Readers probe only these slots and validate the complete
source manifest, including dependencies, before replay. A mismatch leaves
the snapshot available to other trees. Unavailable slots are skipped.
Under one mutation lock, writers reuse identical records, fill a vacancy
or replace the oldest record by modification time. Verification checks the
observed content fingerprint under that lock before retiring a slot.
Eviction costs a fresh discovery pass. Files outside these slots are ignored.

A replayed provider plan seeds discovery. The current body must still record
the lookups it depends on. In particular, error propagation records its
`IntoError` source and target even when a loaded implementation satisfies the
conversion. Settlement can then release the replayed demands without removing
that provider and changing the signature cache inputs on successive runs.
Indexing and dereferencing retain the providers used by place checks,
including writable access. If a trait argument still contains an error
recovery type, discovery waits for a resolved argument before recording
that request. Otherwise an unresolved index can leave a spurious anonymous
argument in the persisted plan even after it resolves to `usize`.

Diagnostics. Providers collect diagnostics in phase order and suppress a
derived report only when a published root has a matching cause identity or
applicable source-span evidence. Independent errors stay visible.

Presentation belongs to `nia-diagnostic::report`. Each diagnostic may name one
dominant causal parent by source path, registered code, and primary source
span. This is a causal forest; `related` locations describe context and never
create ownership edges. Parent resolution uses the complete deduplicated set,
not the current presentation order. Reports emit parents before descendants,
so a display limit cannot retain a child while hiding its parent. Missing,
ambiguous, self-referential, or cyclic parent links leave diagnostics visible
as independent entries; descendants of those entries may still attach.

Explicit cause edges take precedence over stage ordering. Unrelated components
are ordered by category (internal errors first), severity, source ownership,
span provenance, stage, path, span, code, and structured evidence. The final
tie-breaker includes labels, notes, help, suggestions, related locations, causes,
and debug fields, so concurrent publication does not decide which explanation
survives a display limit. Graph traversal is iterative. The tests exhaust all
four-node parent assignments, reverse publication order and display limits,
and exercise a 20,000-entry chain. This is bounded exhaustive validation, not
an unbounded formal proof or an inference of causality from stage order.

Trait resolution exposes semantic failure evidence from `nia-trait-solve`:
missing or hidden implementations, ambiguity, unproven prerequisites, and
missing or incompatible associated types. Associated-type evidence retains
the member and the expected and actual type identities. Body and const checks
use that evidence with the shared explanation protocol in `nia-diagnostic`;
rendering does not parse error messages or rerun trait selection. An unavailable
solver environment or internal failure is distinct from a missing implementation.
Callable shape failures without a selection result use an explicitly unproven
explanation. Proof scopes remain the caller's responsibility: extension-method
visibility must not be substituted for the transitive trait witness scope.
`VisibleTraitImplsQuery` owns that filtering. Const proof, associated projection,
and trait-object conversion consume its admitted facts directly, including
marker and associated-type-only implementations that have no method entry.
Place diagnostics likewise retain obligation evidence separately from storage
failures such as an immutable binding or a read-only pointer.

A diagnostic is filed under the source of the module whose check produced it,
unless it names another file as its own `source_path`; its labels then index
that file, and filing, deduplication, and the stable bundle treat it as that
file's. Text, JSON, causal identity, and persistence share this ownership;
missing source text renders as a byte range, never as a different file's text.
JSON preserves both the cause identity and the resolved report parent.
Body checking uses this for calls. An argument mismatch adds the
callee's parameter as a related location, in whatever file declares it. When
the standard library or a runtime calls user code, a mismatch with the user's
parameter or return type is reported at that declaration, with the toolchain
call as context, so a wrong `main` signature is reported at the user's `main`.

Internal errors. Broken compiler invariants are reported as structured internal
compiler errors (`nia-ice`) that propagate to the CLI boundary instead of
unwinding through it.

## 4. Architectural Data Flows

### 4.1 Type Identity And Storage

`InternedTyId` contains a `TypeStoreId` and a slot index. The handle identifies
a session-local entry; it does not contain the type's semantic meaning.
`TypeStore` owns the meaning, canonicalization map, and immutable kind arena.
Consumers read through the store, while producers receive the narrower
`TypeStoreAppend` capability.

```text
                         +----------------------+
                         | TypeStore            |
                         | canonical TyKind map |
                         | immutable kind arena |
                         +----------+-----------+
                                    ^
                         read       | append synthesized types
                                    |
+--------------+       +------------+-------------+       +----------------+
| signatures   | ----> | TypeStoreAppend          | <---- | body checking  |
| normalization|       | module-scoped capability |       | layout/backend |
+--------------+       +--------------------------+       +----------------+
        |
        | publishes
        v
InternedTyId { store_id, index }
        |
        ├─> TypeStore::get(id) -> TyKind
        └─> layout / trait solving / lowering
```

The store boundary prevents two failure modes. A foreign-session handle is
rejected before a phase interprets it, and a phase cannot mutate unrelated
semantic entries while reading a type. Structural equivalence is applied to
`TyKind` payloads; raw handle equality is reserved for exact identities and
fast paths.

The type model distinguishes representation-bearing and unsized forms:

```text
TyKind
├── scalar: Primitive, Vector
├── aggregates: Tuple, Array, Nominal
├── memory views: Pointer, VolatilePointer, Slice, SlicePointee
├── callable: FunctionPointer, CallablePointee, Callable, ClosureState
├── language wrappers: Optional, ErrorUnion, Range
└── semantic forms: Projection, BuiltinType, BuiltinTrait, Error, ConstOnly

CallablePointee --unsized signature--> Callable --two pointer words--> runtime view
```

`CallablePointee` is a signature-bearing unsized type. `Callable` is the sized
read-only or writable view. Canonicalization converts a pointer to a callable
pointee into the corresponding callable view, so an invalid one-word
representation cannot escape into later phases.

### 4.2 Semantic Products And Runtime IR

Body checking consumes declarations, types, names, trait results, and const
facts. It publishes two products with different consumers:

```text
    AST body + semantic inputs
                |
                v
        +---------------+
        |nia-body-check |
        +-------+-------+
                |
       +--------+--------+
       |                 |
       v                 v
+--------------+  +--------------+
| SemanticFacts|  | BodyIr       |
| expression   |  | typed body   |
| types/calls  |  | static init  |
| adaptations  |  | source shape |
+------+-------+  +------+-------+
       |                 |
       | reachability    | lowering
       v                 v
+--------------+   +--------------+
| executable   |   | FunctionIr   |
| facts        |   | blocks, ops, |
+--------------+   | terminators  |
       |           +------+-------+
       |                  |
       +--------+---------+
                v
    backend planning/lowering
```

`SemanticFacts` records semantic facts that are useful without reconstructing the
source body. `BodyIr` retains checked source-shaped expressions and static
initializers. `FunctionIr` is a separate runtime representation: control flow,
`defer`, places, calls, and scopes are explicit in blocks and terminators.

LLVM emits the function and its deferred control-flow graphs through the
same block and terminator lowering. A registration captures the preceding
actions in its lexical scope and enclosing scopes. An exit runs the actions
for the scopes it leaves in reverse order. A deferred return, propagation
failure or loop jump chooses a new destination using the captured prefix.
Normal completion resumes the saved continuation. Two cleanup paths share
code when both the registration and its successor block agree.

A checked call is represented by its resolved callee identity rather than by
the original path text:

```text
source:  value.method[T, N](arg)
             |
             v
SemanticFacts: receiver type, method definition, T, N, coercions
             |
             v
FunctionIr: FunctionCallee::Method {
              def_id, arg_module_id, self_arg, args, const_args,
              receiver_kind, receiver, ...
            }
```

Function lowering and backend lowering therefore never resolve names again. The
callee carries the complete identity required for instance planning; trait
arguments, method arguments, const arguments, and receiver substitutions remain
separate fields.

Extension call instances carry the full declaration-order binder, including
inherited extension parameters and method-owned parameters. Type and const
arguments use independent cursors when reconstructing substitutions; a concrete
type alias retains its own declaration binder rather than inheriting the binder
of its expanded target.

Source trait dispatch uses the trait solver to select an implementation. Backend
materialization looks up the witness by the selected module, implementation,
trait, and method identity; it does not repeat applicability or specificity
selection. Body checking, reachability, and executable lowering consume the same
provider-owned normalized implementation headers. Raw declaration facts are
not a second source of solver input, and backend lowering does not merge local
alias tables to repair unnormalized headers.

Trait method contracts compare binders by position and parameter kind, including
const parameter types. Method-owned binders are alpha-normalized before owner
arguments are substituted, so impl arguments cannot be captured by identically
named method parameters. Substitution covers parameters, return types, predicates,
trait arguments, and associated type bindings. Predicate comparison ignores
source spans and declaration order while preserving the required constraints.

At a static trait call, arguments from an assumed bound belong to the caller.
An implementation can leave arguments open after receiver matching. Body
checking infers those from call arguments, updates the trait instance once
and checks the method predicates with the receiver substituted for `Self`.
It records method arguments from the completed substitutions, including
inferred constants. A default instance combines the trait arguments with
the method arguments, keeping a separate ordered list for each kind.
Receiver methods and associated functions use the same completion step.
Diagnostics reconstruct the declaration order of type and constant arguments
from the owning definition. Failed bounds, associated projections, object
types and ambiguous method candidates display the applied trait, including
the constants that distinguish implementations.

Before body checking, explicit type roots resolve both evaluated array lengths
and symbolic const expressions. Reachability can then match an implementation
parameter that occurs in both a receiver array length and a trait argument,
even when the length was written as a computation such as `1 + 1`.

Types synthesized during body checking use the same recursive alias normalizer
as explicit types, including aliases nested in callable signatures and trait
arguments. A body-local cache retains these additional normalized identities;
foreign aliases are obtained from raw signature facts.

Conversions must preserve source evaluation in checked IR. In particular, a
Body IR closure-to-function-pointer node retains its source expression until
function lowering has evaluated it and extracted any inline closure entry.
Only Function IR reduces the result to a closure entry identity. Walks for
closure discovery, provenance, executable dependencies, and local allocation
all traverse the conversion source.

Expected-type adaptations are semantic facts as well. In particular, implicit
address formation is recorded separately from pointer-array-to-slice views:
`T -> &T` may create storage, while `&[T; N] -> &[T]` creates a slice view.
Callable adaptations are separate facts too: a function item or a capture-free
closure becomes a thin function pointer, and a closure state or function
pointer becomes a callable view, so a function item passed to a view is two
recorded steps. Lowering consumes these facts in order and never reconstructs
an address or callable adjustment from source syntax. Explicit `as` casts and
`.?` error conversions remain separate operations because they have different
evaluation and dispatch rules.

### 4.3 Executable Closure And Backend Partitioning

Executable emission does not lower every checked body. It first computes a
fixed point from entry points and semantic references:

```text
runtime entry symbol -> program::main
    |
    v
SemanticFacts / FunctionIr references
    |
    ├──> direct functions and globals
    ├──> generic function and method instances
    ├──> trait implementations and vtables
    ├──> static addresses and type-only module owners
    |
    v
ExecutableReachability
    ├── functions: HashSet<GlobalDefId>
    ├── globals: HashSet<GlobalDefId>
    ├── modules: runtime body owners
    └── type_modules: layout/signature-only owners
    |
    v
Monomorphization
    └── MonoInstance { def_id, self_arg, args, const_args, symbol }
    |
    v
BackendLowering
    ├── BackendProgram: ordered BackendModule values
    ├── owner directory: definition and generated-item ownership
    ├── partition plan: independent codegen units
    └── optimization report
    |
    v
LLVM module tasks -> object files -> linker -> executable
```

`modules` and `type_modules` are distinct. A module may be required for a
type, trait, or layout fact without contributing a runtime body; keeping the
two apart prevents compile-time or type-only dependencies from becoming
runtime entry points.

Backend lowering first creates program-wide ownership and then finalizes module
products. Codegen partitions are derived from ordered backend modules, so LLVM
tasks run independently while sharing the same program-level indexes and
canonical type store.

### 4.4 Query Products And Cache Ownership

Query keys, products, and storage policies form one contract:

```text
+------------------+       +----------------------+       +-------------+
| typed query key  | ----> | provider execution   | ----> | query slot  |
+------------------+       +----------+-----------+       +------+------+
                                      |                          |
                                      | records dependencies     |
                                      v                          v
                              QueryDependencyGraph        product ownership
                                                                 |
                                     +---------------------------+----------------+
                                     |                                            |
                                     v                                            v
                               CacheOwnedArc                              SingleConsumerOwned
                          shared immutable product                      one consumer moves value
```

A cache-owned product may be shared by multiple consumers and fingerprinted when
its query contract permits it. A single-consumer product moves out of its slot
and therefore does not retain a reusable value fingerprint. Source replacement
enters a retirement barrier, drains active work, removes obsolete keys and
graph edges, and then admits new queries. Persistent caches are an additional
storage layer under the rules in [section 3](#3-cross-cutting-rules); they do
not replace in-memory dependency tracking.

## 5. Crate Index

Layers follow [section 2.3](#23-crate-dependency-layers). Each crate's
crate-level rustdoc is the detailed reference.

| Crate | Responsibility |
| --- | --- |
| **Product surface** | |
| `nia-cli` | The `nia` command: argument parsing, toolchain resolution, command dispatch, ICE boundary. |
| `nia-build` | Bootstrap and invocation of `nia build`: runs `build.nia`, decodes its plan, executes actions; plan projections and generated-source maps shared with the language server. |
| `nia-build-plan` | Immutable build-plan model, codec, and graph validation. |
| `nia-lsp` | The `nia-lsp` language server: editor sessions over the loader and compiler queries, workspace indexing, verified rename and code actions. User-facing behavior is in [`editors/README.md`](../../editors/README.md). |
| **Orchestration** | |
| `nia-driver` | Request sequencing, artifact production, object/archive/executable caches, linking. |
| `nia-compiler-query` | Session-owned compiler query facade and registry joining loader facts to semantic and backend products. |
| `nia-loader-query` | Source loading, module discovery, incremental reparsing, persistent frontend products. |
| `nia-loader-contract` | Data contract between loading and compilation: loader facts, module snapshots, provider demands. |
| **Native backend** | |
| `nia-codegen-llvm` | Backend IR validation and LLVM IR, object, and LTO bitcode emission. |
| `nia-llvm` | Typed, fallible wrappers over the LLVM C API, including the module pipeline and the LTO coordinator. |
| `nia-linker` | Typed linker and archiver invocation, LLD flavor selection, link cache identity. |
| **Backend model** | |
| `nia-backend-ir` | Validated, target-independent program representation consumed by codegen. |
| `nia-backend-lower` | Program-wide planning and lowering of function IR into backend IR, with module-level optimization. |
| **Executable planning** | |
| `nia-executable-facts` | Per-item executable dependency facts extracted from typed bodies or semantic facts. |
| `nia-executable-reachability` | Least-fixed-point closure of functions, globals, and modules reachable from entry points. |
| `nia-monomorphize` | Concrete generic instance collection with type and const substitution. |
| `nia-function-lower` | Lowering of checked Body IR into validated function-level control-flow IR. |
| `nia-function-opt` | Policy-driven function-local optimization passes. |
| **Semantic analysis** | |
| `nia-abi-layout` | Checked target layout arithmetic shared by the compiler and library record readers. |
| `nia-layout` | Semantic type resolution, concrete layouts and field offsets using `nia-abi-layout`. |
| `nia-abi-check` | C ABI boundary validation and internal Nia signature classification. |
| `nia-trait-solve` | Trait selection, associated types and consts, intrinsic trait semantics. |
| `nia-program-signatures` | Program-wide signature views, extension discovery, trait-impl indexes. |
| `nia-const-eval` | Environment-parametric interpreter for const IR. |
| `nia-const-check` | Staged type checking and validation of compile-time expressions. |
| `nia-static-check` | Validation of `static` initializers against relocatable static data. |
| `nia-flow-check` | Syntax-level control-flow diagnostics. |
| `nia-body-check` | Typed body checking producing semantic facts and `BodyIr`. |
| `nia-escape-check` | Escape analysis: closures and callable views across calls, and addresses of a function's own storage that outlive its call. |
| `nia-pattern-analysis` | Pure usefulness and exhaustiveness analysis over pattern matrices. |
| `nia-constructor-check` | The single report of the constructor generic-argument rule, in every expression and pattern position. |
| `nia-sema` | Shared validation primitives: const value capabilities, implicit address classification, array lengths, arity, field sets, and constructor generic arguments. |
| **Declaration and resolution** | |
| `nia-target-config` | Evaluation of target, profile, and test conditions; pruning to the active item tree. |
| `nia-provider-summary` | Conservative extension-provider summaries and cross-module provider demands. |
| `nia-defs` | Stable definition identities, namespaces, lexical scopes, and extension indexes. |
| `nia-imports` | Module maps, stable module identities, and the module graph. |
| `nia-public-surface` | Exported module surfaces and lexical `using` scopes. |
| `nia-type-resolve` | Resolution of type names to definitions, primitives, and generics. |
| `nia-type-lower` | Lowering of type syntax into canonical type ids. |
| `nia-item-signatures` | Module-local declaration signatures. |
| `nia-type-normalize` | Alias expansion and canonicalization of interned types. |
| `nia-value-resolve` | Resolution of value paths, qualified values, and associated values. |
| `nia-local-resolve` | Local bindings, lexical uses, and type-prefix identities. |
| **IR data models** | |
| `nia-sema-ir` | Persistent semantic fact schema keyed by definitions, locals, and node keys. |
| `nia-const-ir` | Early and resolved const-capable IR. |
| `nia-body-ir` | Typed, source-shaped checked bodies (`BodyIr`). |
| `nia-function-ir` | Function-level control-flow IR and its invariant validator. |
| `nia-static-ir` | Static initializer IR and relocation reference extraction. |
| `nia-ir-names` | Stable names for function-IR locals and promoted allocations. |
| `nia-mangle` | Canonical `_N` linker symbols and type-name encodings. |
| **Syntax** | |
| `nia-lexer` | Byte-offset tokenizer. |
| `nia-syntax` | Grammar, recovery, syntax diagnostics, and the lossless green/red tree. |
| `nia-ast` | Semantic-free AST nodes with spans and node identities. |
| `nia-ast-walk` | Structural AST traversal. |
| `nia-parser` | Lowering of finished syntax trees into AST with origin tables. |
| `nia-literals` | Numeric, character, and string literal decoding. |
| `nia-item-tree` | Module item trees before and after conditional selection. |
| **Shared foundation** | |
| `nia-query` | Query storage, dependency tracking, invalidation, cycle detection, bounded parallelism. |
| `nia-ty` | Type model and session-wide canonical `TypeStore`. |
| `nia-ids` | Session-local typed ids and the builtin registry. |
| `nia-symbol` | Stable hashed symbol identities and the well-known language symbol registry. |
| `nia-symbol-table` | Concurrent reverse text storage for symbols. |
| `nia-source` | Source identities, revisions, paths, and concurrent source storage. |
| `nia-span` | Half-open source ranges. |
| `nia-node-id` | Session-local syntax node handles and revision-stable node keys. |
| `nia-diagnostic` | Structured diagnostics, persistence, and rendering. |
| `nia-ice` | Structured internal compiler errors. |
| `nia-hash` | Deterministic non-cryptographic hashing for internal maps. |
| `nia-timing` | Timing, trace events, and optional heap accounting. |
| `nia-target` | Typed model of the maintained compilation targets. |
| `nia-compat` | Protocol registry: format magic, the release-derived protocol epoch, and build-protocol name rules. |
| `nia-opt` | Declarative optimization policy matrix. |
| `nia-package-metadata` | Relocation-independent package, module, and definition identities; stable type graphs. |
| `nia-git` | Nia-owned Git transports (local, `git://`, HTTP(S), SSH), verified checkout of package dependencies, and the HTTPS fetch used by the registry client. |
| `nia-toolchain` | Toolchain resource discovery, compatibility and compiler cache identity. |
| `nia-alloc` | Process allocator (mimalloc) installed by every binary that compiles Nia; optional counting wrapper. |
| **Test infrastructure and repository tooling** | |
| `nia-test-support` | Resource-accounted child-process helpers for workspace tests. |
| `nia-maintain` (`maintain/`) | Repository audits, reports, and performance baselines run as `cargo maintain`; see [`maintain/README.md`](../../maintain/README.md). |
