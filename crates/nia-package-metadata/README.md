# nia-package-metadata

`nia-package-metadata` owns package identity, `nia.toml` manifests and
workspaces, dependency graph resolution, the registry client and cache, and
`nia.lock`. [`nia-build`](../nia-build/) calls it before running a build
script; Git checkouts go through [`nia-git`](../nia-git/). It also owns the
stable module, definition, and type identities that compiler-owned sections
embed; those encoders are documented in the crate's `//!` docs.

This README is the implementation contract for versions, resolution, the
registry formats, the lockfile, and package source identity. The user-facing
manifest syntax is in
[Manifest Reference](../../docs/reference/manifest.md).

| Source | Owns |
| --- | --- |
| [`src/lib.rs`](src/lib.rs) | Identities, manifests and workspaces, source fingerprints, graph resolution and the version solver, fetching, `nia.lock`, and `nia update` |
| [`src/registry.rs`](src/registry.rs) | Registry endpoints, index and archive validation, HTTPS fetch, and the validated cache |

## Package Versions

Every package identity uses a strict SemVer 2.0.0 version, whether its source
is a workspace member, path, Git checkout, or registry archive. Versions are
parsed into a SemVer value at package metadata boundaries; an unchecked string
is never retained as the identity. Prerelease and build metadata follow
SemVer. Development versions such as `0.3.0-dev` are valid SemVer values.

Package release versions and source selectors are separate concepts. A package
version identifies the declared release of the package contents. Git `rev`,
`tag`, and `branch` select source revisions and never substitute for, or relax,
the package version. Path and Git manifests must declare a valid SemVer
version too.

## Dependency Declarations And Resolution

The dependency source forms and SemVer requirement syntax are user-facing and
are specified in
[Dependency sources](../../docs/guides/packages.md#where-a-dependency-comes-from) and
[Registry dependencies](../../docs/guides/packages.md#registry-dependencies).
The parser accepts exactly one source per dependency and never infers a
compatibility operator for a bare version. Registry dependencies select
immutable published package versions. No source fallback or implicit override
is permitted.

The manifest reader reads all five dependency tables into `DependencyScope`
values: `Build`, `Runtime`, `Development`, `Optional`, and `Lazy`. The resolver
resolves, fetches, and locks the build, runtime, optional, and lazy
dependencies of every package in the graph, but the development dependencies
of the graph's root packages only (the package, or the workspace members
being resolved), because only a root's tests are built.

The resolver selects one version per `(namespace, name)` across that complete
graph: it intersects all requirements and selects the highest stable version
that satisfies them. SemVer build metadata remains part of package identity
but does not affect precedence; among candidates of equal precedence, the
resolver selects the lexicographically greatest canonical version text, so the
result does not depend on index record order. Prereleases are eligible only
when a requirement explicitly admits that prerelease. A conflict reports each
requiring package, its constraint, and its dependency chain. An alias declared
twice in one manifest is rejected; an alias may differ from the package name.
Multiple versions of the same identity are unsupported.

## Registry

Registries are named endpoints configured in the root manifest; the
`[registries]` syntax and the workspace-member rule are in
[Registry dependencies](../../docs/guides/packages.md#registry-dependencies).
There is no built-in registry: `nia` is only a conventional name, and fetching
from an unconfigured name fails. `RegistryEndpoint::new` requires every
endpoint base URL to be `https://` without credentials, a query, or a
fragment, and the index is fetched from `<base>/index.toml`.

A versioned index maps `(namespace, package, version)` to an immutable archive
URL and cryptographic digest. Index and archive fetches go through
`nia_git::fetch_https_with_limit` with the index or archive size bound and
never send credentials. The index and archive format are versioned and
validated strictly; unknown schema versions and malformed records fail
closed. The registry distributes packages but does not define package
semantics. Publishing, namespace ownership, account management, private
registry authentication, and signing are not part of this crate.

Archive digests are verified before extraction, metadata and archive sizes
are bounded, path traversal and escaping links are rejected, and cache entries
are published atomically only after validation. Registry source identity stays
distinct from Git and path identity. Within one resolved graph, a
`(namespace, package)` identity must come from exactly one named registry;
requesting it from several registries is an error rather than a merge of
unrelated indexes. Credentials never enter manifests, lockfiles, cache keys,
or diagnostics.

The v1 index is a bounded TOML document with `schema_version = 1` and a
`packages` array. Each record contains `namespace`, `name`, `version`,
`archive_url`, and `archive_digest`. Package segments are lower-case ASCII
letters, digits, and `-`, and records are strictly sorted by their textual
`(namespace, name, version)` tuple. Versions are strict SemVer, archive URLs
are HTTPS without credentials, query, or fragment components, and digests use
`blake3:` followed by 64 lower-case hexadecimal characters. Unknown fields,
schema versions, duplicate records, and records outside the size or count
limits are rejected.

The v1 archive is an uncompressed binary stream: eight bytes `NIAPKG\0\0`,
little-endian `u32` schema `1`, and little-endian `u32` entry count. Every
entry contains a `u8` kind (`0` file, `1` directory), a little-endian `u32`
UTF-8 path length, the path bytes, a little-endian `u64` content length, and
the content bytes. Entries are strictly sorted by unique normalized relative
path. Paths cannot contain separators that escape the destination, empty,
`.` or `..` segments, backslashes, NULs, or colons. Directories have zero
content length; links and unknown entry kinds are not part of the format.
Every path component must also be valid on Windows: reject reserved device
names, `.git` aliases, trailing dots or spaces, control characters, invalid
filename punctuation, and components exceeding either 255 UTF-8 bytes or 255
UTF-16 code units. Reject paths that collide under Unicode lowercase folding,
including collisions in implicit parent directories, so one archive has the
same tree identity on case-sensitive and case-insensitive filesystems.
Indexes are limited to 1 MiB and 100,000 records. Archives are limited to
256 MiB, 100,000 entries, and 4096 bytes per path. The complete archive is
digest-checked before decoding, and extraction validates the complete tree,
writes to a newly allocated staging directory, and atomically publishes it.

## Lockfile

`nia.lock` schema version 2 is authoritative for every selected source. Each
entry has a tagged source record. Path records contain the owning package
identity, declared relative path, target package identity, and source
fingerprint. Git records contain the canonical URL, selector, resolved commit,
and source fingerprint. Registry records contain
registry identity, package namespace/name, selected SemVer version, archive
digest, and source fingerprint. They cannot depend on mutable index responses
after locking. A package coordinate can be bound to only one registry in a
lockfile. Schema version 1 and any unknown schema are rejected without being
migrated or rewritten; users regenerate the lockfile with the current resolver.

The `nia build --locked` and `--offline` flags and `nia update` are described
for users in
[Registry dependencies](../../docs/guides/packages.md#registry-dependencies).
They map onto `LockPolicy` and `update_lock`. With `LockPolicy::locked`, the
resolver fails instead of adding, changing, or removing a lock entry, and it
never fetches: a locked Git or registry source must already be in the package
or registry cache. `LockPolicy::offline` permits lock changes but reads
registry indexes and archives and Git checkouts from the caches only.
`update_lock` returns each changed entry so that the CLI can report registry
version changes separately from Git revision changes. Unchanged resolution
leaves lockfile bytes untouched. A workspace update holds the package state
lock across all member resolutions, intersects their registry constraints in
one graph, and either publishes the complete result or restores the original
lock before releasing the lock. Rollback restores the original bytes,
including formatting, or removes a newly published lockfile when no lockfile
existed before the update. The transaction also covers reading the published
result for change reporting.

## Graph Restarts

Registry graph resolution may restart from the root when a later dependency
constraint changes an already selected release. Each restart carries explicit
candidate overrides and is bounded; the resolver reports a non-converging graph
as an error instead of accepting multiple versions of one registry package.
Cached locked releases contribute constraints to the same graph as newly
selected releases. A graph restart applies its candidate overrides before
reusing a cached selection, so adding a compatible requirement can select a
lower release without repeatedly restoring the previous locked version.

## Compatibility

The manifest, index, archive, and lockfile rules have no compatibility mode.
Before Nia 1.0, a change that makes the package model coherent is made
directly, and obsolete formats stay rejected.

## Native Library Indexes

`src/library.rs` owns the experimental `.nialib` record, closed source
interface, native artifact role and digests, and client export requirements.
The index binds a target and protocol epoch and currently requires the exact
producing compiler executable. A direct library dependency records its module
alias, complete library identity, a package-relative child index path and,
when native exports were used, the sorted `ClientRequirements` roots consumed
by the publisher. The path is validated as a bounded relative path under the
package's `dependencies/` tree. Requirements must agree with the recorded
identity and target. The build layer resolves the child index, checks its
requirements and verifies its native files before link planning.

Index dependencies do not encode build-machine paths or registry coordinates.
The publisher bundles the selected child package. Two transitive copies with
one identity are accepted only when their index bytes agree, then share one
native link owner. A different index claiming that identity is a resolution
error. `.nialib` dependency closure and replacement checks remain experimental
and do not establish cross-compiler compatibility or shared-image installation
behavior.

## Source Identity

A package source identity walks only the selected roots, skips excluded and
symlinked entries, and streams file contents into BLAKE3 fingerprints. The
walk is iterative and rejects source trees with more than one million regular
files before publishing an identity. Manifest source-root and exclude paths are
normalized as slash-separated, package-relative lexical paths before they enter
the identity, so redundant `.` components and separators cannot create a second
identity for one selection; parent, absolute, drive-prefixed, and backslash
paths are rejected. Fingerprints frame both the count and the entries of each
source-root and exclusion list.

Canonical package text escapes each namespace, name, and version component
before joining them as `namespace/name@version`. Percent signs, delimiters,
control bytes, and non-ASCII UTF-8 bytes use uppercase percent encoding, so
distinct component tuples cannot share a text identity. Local `nia.toml`
manifests are limited to 1 MiB; readers consume at most one byte beyond that
limit and reject oversized input before decoding UTF-8.
