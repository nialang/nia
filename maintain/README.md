# Repository Maintenance

This directory owns the repository maintenance subsystem. Its `nia-maintain`
Rust binary is a normal workspace member: the root `Cargo.lock`, rustfmt,
Clippy, and workspace tests own its dependency and correctness boundaries. The
`cargo maintain` alias in `.cargo/config.toml` runs it, so maintenance needs no
second language runtime or package manager.

Commands are grouped by purpose:

```text
cargo maintain audit compatibility
cargo maintain audit std-build-host
cargo maintain audit system-imports
cargo maintain report crate-boundaries
cargo maintain report llvm-ir target/nia-perf/runner.ll --limit 20
cargo maintain report storage --age
cargo maintain baseline compiler
cargo maintain baseline competitive
cargo maintain baseline compare <baseline.json> <candidate.json>
cargo maintain baseline build
cargo maintain check
```

`audit` commands enforce repository invariants and return no report on success.
`report` commands print deterministic reports for maintainers without changing
the repository. `baseline` commands own repeatable measurements and their
machine-readable schemas. `check` runs every fast repository audit; Cargo owns
compilation, Clippy, and tests, and the command does not run compiler or build
baselines.

## Reports

- `report crate-boundaries` prints a tab-separated table of each workspace
  crate's non-empty Rust source lines, public item count, and workspace
  dependencies and dependents (production and development-only).
  `--max-rust-loc` and `--max-production-dependents` keep only crates at or
  below those values.
- `report llvm-ir` reads a saved `nia emit --llvm` artifact without invoking
  the compiler. It uses each module's `source_filename`, ranks modules and
  defined functions by instruction count and memory/aggregate operations, and
  demangles canonical `_N...` symbols when possible. Use `--json` for
  machine-readable attribution; the text report lists the top 20 entries
  unless `--limit` selects another count.
- `report storage` reads only the immediate children of `target` by default.
  It reports each path, a layout hint, direct child count, and
  modification time. `--age` adds whole-day ages, `--older-than-days N`
  filters by that age, `--root PATH` selects another root, and `--json`
  produces structured output. The default budget is 100,000 entries across
  the listing and direct counts. An incomplete count appears as `null` in
  JSON or `-` in text. The report never deletes files.
- Select a Cargo profile with `--root target/x86_64-pc-windows-msvc/debug`
  or the equivalent host, target or custom profile directory.
  A regular `.cargo-build-lock` and a real `build` or `.fingerprint`
  directory identify build storage. A regular `.cargo-artifact-lock`
  alongside `examples` identifies artifact storage. Only build storage
  supports `--group-cargo`. Older layouts with a top-level `.fingerprint`
  can include examples in the build directory. A general `.cargo-lock`
  with `.fingerprint` suffices for a combined profile when no separate
  artifact lock is present.
  The inventory distinguishes build intermediates, dependencies, incremental
  state, fingerprints, examples and coordination files before filtering by age.
  Layout hints do not establish ownership or whether a build is active.
- Use `--entry NAME` once to scan only one immediate child. For example,
  `cargo maintain report storage --root target/debug --entry incremental --measure-bytes --max-depth 4 --max-entries 50000`
  spends the descendant budget on incremental state. The exact name must
  exist. Sibling metadata still counts against the top-level budget and
  supplies layout hints. Age filtering applies to the selected row.
- Add `--group-cargo` to a measured `--entry build`, `--entry deps` or
  `--entry incremental` walk in a recognized profile. The report reserves
  all immediate members under the selection before walking them in path order.
  Use depth 1 or greater and omit age options. A budget too small for the
  profile and member listings fails. Groups are sorted by measured bytes.
  `members` counts paths directly under the selection. `distinct_hashes`
  counts different observed filename hashes per stem, including immediate
  unit directories inside named build parents. Repeated extensions and
  codegen objects for one hash count once. The unknown group has no hash
  count (`null` in JSON, `-` in text). A build directory stays unknown
  when the walk could not list all its immediate children and saw no
  nested unit. This prevents a hash-like package suffix from being
  counted as a unit. Partial counts are lower bounds. Check
  `incomplete_members` and `measurement_complete` before ranking groups.
  An unrecognized stem appears as `null` in JSON or `<unknown>` in text.
  The stem is a filename hint. Several packages can have a target of the
  same name and one package can produce several targets.
- Point `--root` at the test storage directory or a directory inside it.
  The report recognizes `test-process-scratch`, `test-artifact-cache`,
  `test-resource-slots` and `test-coordination` under custom roots as well.
  In a process or cache registry, a directory needs an exact regular sibling
  lease to receive its role. The report checks the listing before filtering
  ages and never opens a lock. A `link` row covers symlinks and reparse points.
  The mixed `target/scratch` directory has its own `scratch` label.
- `report storage --root target/scratch --measure-bytes --max-depth 2 --max-entries 20000 --json`
  adds logical file sizes. Each top-level entry costs one visit before age
  filtering. A root too wide for the budget fails without printing partial
  rows. Remaining visits cover descendants in top-level path order. Depth
  starts at zero for each row and can reach 64. The maximum budget is
  1,000,000. A row with `measurement_complete=false` gives a lower bound.
  `measurement_status` reports `complete`, `depth-limit`, `entry-limit`,
  or `depth-and-entry-limit`. If no visits remain to start a directory,
  `skipped-entry-limit` means its contents were never inspected.
  Set `--max-descendants N` to cap each row (or each member before Cargo
  grouping) at N descendant visits. This positive limit is optional and
  stays within the shared budget. Rows stopped by this cap report
  `descendant-limit` or `depth-and-descendant-limit`. When both budgets
  run out together the report identifies the shared entry limit.
  Reaching either limit leaves further directories unopened. Even an empty
  directory has an unknown count until the report can inspect its contents.
  Hard links count per path. Links and reparse points contribute no bytes.

## Repository Audits

- `audit compatibility` keeps persisted identities in one owner: fingerprint
  domains are owner-local typed constants without numeric version suffixes and
  are declared once, registered format magic is defined only in `nia-compat`,
  and only `nia-compat` reads the release version. The version audit uses
  Rust tokens to skip comments while checking literals and macro arguments.
- `audit system-imports` requires `lib/imports/windows/*.def` to list exactly
  the Win32 `extern fun` declarations in the Windows sources, because the linker
  builds their import libraries from those files.
- `audit std-build-host` checks the standard-library module closure a build
  runner compiles against `fixtures/std-build-host-dependencies.json`. A new
  module on that path changes the closure; review it, then update the fixture
  from `--print`.

All three run as part of `cargo maintain check`.

## Performance

Compiler, competitive (Nia, Rust, and Zig), and build workload definitions,
baseline comparison rules, and managed CI trend artifacts are documented in
[`performance.md`](performance.md).

## Adding Commands

Do not add another top-level executable; add a typed command to
`nia-maintain` whose domain module can be tested directly. Fixtures belong in
`maintain/fixtures/`, integration contracts in `maintain/tests/`, and
implementation tests beside their owning Rust modules.
